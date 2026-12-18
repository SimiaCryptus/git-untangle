Exactly. That collapses the design considerably. **FUSE, virtual trees, custom object resolution, and even most of the workspace machinery are optional later optimizations, not the core.**

The core is basically:

> **pgit is Git with a normalized repository cache. Every working repository is a local clone/materialization of a cached bare repository, never an independent network clone.**

So the invariant is:

remote repo

	↓ fetch once / update

\~/.pgit/repos/\<repo\>.git   	← canonical local bare cache

	↓ local clone

workspace/foo              	← disposable materialization

	↓ local clone

workspace-2/foo            	← another disposable materialization

That makes the implementation thesis much tighter.

### **Three objects**

**Cached repository**

The durable local copy of the Git repository. Bare. This is where network fetches go.

**Materialization**

An ordinary Git repository created cheaply from the local cached repository.

**Workspace**

Just a mapping/layout of those materializations.

And critically:

**A materialization is boring Git.**

No special filesystem semantics. No requirement that programs understand pgit. `git status`, IDEs, build tools, hooks, etc. encounter an ordinary checkout.

### **Then `pgit clone` basically changes meaning**

Conceptually:

pgit clone \<remote\> \<path\>

means:

ensureCached(remote)

updateCache(remote)

cloneLocally(cache, path)

And:

pgit spawn foo

is mostly:

for repo in workspace(foo):

	cloneLocally(cache(repo), destination(repo))

	checkout(repo.revision)

So **network acquisition and filesystem materialization become separate operations**, which really is the pnpm-like part.

### **This also changes the tech-stack discussion**

I wouldn't architect pgit around FUSE at all.

The central implementation problem is much more mundane and tractable:

* repository identity and canonicalization  
* bare-repository cache management  
* local clone semantics  
* ref/fetch synchronization  
* workspace manifests  
* lifecycle/GC  
* concurrency and locking  
* making ordinary Git operations performed inside materializations reconcile cleanly with pgit

And that's exactly where we should discuss stack choices.

In particular, the big decision becomes:

> **Does pgit primarily shell out to `git`, use a Git library, or combine the two?**

My instinct for v1 is aggressively **shell out to Git**. You're wrapping Git's storage semantics rather than reimplementing them. A Git library becomes interesting only where inspecting/manipulating repositories through subprocesses becomes painful.

I'd actually sharpen the project thesis to:

> **pgit is a caching and workspace layer over Git. It maintains one durable local bare copy of each repository and creates disposable ordinary Git repositories from that cache. Network cloning becomes repository acquisition; local cloning becomes materialization.**

That is a *much* smaller and cleaner thing to build than where the document wandered with virtual filesystems, while preserving the architectural payoff.

Yes. **That changes what I think the actual product is.**

The cache is the enabling mechanism. **Submodule graph materialization is the product.**

Git already represents a submodule fairly cleanly at the data-model level: the superproject tree contains a gitlink pointing at a specific child commit, while `.gitmodules` supplies path/URL information. The ugliness comes from how Git turns that graph into nested physical repositories. [\[git-scm.com\]](https://git-scm.com/docs/gitsubmodules/2.52.0.html)

So pgit can preserve Git's *declarative* submodule model while replacing its materialization algorithm.

### **The core loop**

For every node encountered:

materialize(repo R, commit C, path P):  
	cache \= ensureCached(R)  
	checkout \= localClone(cache, P)  
	checkout(C)  
	for each gitlink in tree(C):  
    	resolve submodule URL  
    	materialize(childRepo, childCommit, P / childPath)

But crucially, **recursion is over `(repo identity, commit)` nodes, not blindly over directories**.

That lets the graph be genuinely weird:

A@a1  
 └─ libs/B → B@b7  
         	└─ integration/A → A@a0  
                            	└─ ...

The repository relationship may therefore be cyclic while a particular historical expansion might terminate, or it may actually recurse forever.

That's where pgit gets interesting. The graph traversal needs explicit cycle semantics rather than pretending that "submodules form a tree."

For example, while expanding:

(A, a1)  
(B, b7)  
(A, a0)

that's not yet necessarily a cycle, because `A@a0 != A@a1`.

But encountering `(A,a1)` again is an exact graph cycle:

A@a1 → B@b7 → A@a0 → C@c4 → A@a1

At that point pgit can stop physical recursion and represent the edge as already-resolved/cyclic rather than attempting infinite nested checkout.

That gives you the cursed macro-repo case almost naturally.

## **And local clones are particularly appropriate**

Git documents that cloning from a local repository already uses local optimizations, including hardlinking objects when possible. It also has `--shared`, which uses alternates, although Git explicitly warns that the resulting repository depends on objects remaining reachable in the source. [\[git-scm.com\]](https://git-scm.com/docs/git-clone/2.27.0.html)

So I'd **avoid making `--shared` the correctness foundation**.

Instead:

remote  
   ↓  
durable bare cache  
   ↓ ordinary local clone  
materialization

Let Git decide its normal safe local-clone optimization. Then the cache is an optimization/source of truth for acquisition, while each materialized repository remains normal enough that deleting or rebuilding the cache doesn't conceptually define the repository format.

### **This gives pgit a nicely tiny architectural boundary**

pgit wraps:

clone  
submodule init/update  
recursive submodule operations  
fetch/pull \--recurse-submodules  
status across graph  
possibly commit/push across graph

but **does not wrap ordinary leaf-repository Git unnecessarily**:

git add  
git diff  
git log  
git blame  
git commit 	\# within one repo  
...

And I'd make this the foundational statement:

> **pgit interprets Git submodules as a repository graph, not as a recursive cloning instruction.**

That's much sharper than "better submodules."

A normal Git submodule physically becomes a working directory whose Git directory is generally stored under the superproject's `$GIT_DIR/modules`; Git describes the superproject as tracking that submodule through the gitlink and `.gitmodules` metadata. [\[git-scm.com\]](https://git-scm.com/docs/gitsubmodules/2.52.0.html)

pgit says: *cool, we'll keep the gitlink semantics, but we own realization of that graph.*

That means the architecture I'd discuss in the design doc is now basically four pieces:

1. **Git process adapter**  
    Aggressively shell out. Capture structured-enough output, exit state, environment, tracing.

2. **Repository cache**  
    Canonical repository identity → durable bare repository.

3. **Submodule graph resolver**  
    `(repo, commit)` → gitlinks → resolved child `(repo, commit, path)` edges, with explicit cycle detection.

4. **Materializer**  
    Graph edge → ordinary local clone/check-out at the requested logical location.

And then **workspace** almost falls out as:

> A workspace is a materialized traversal of a Git repository/submodule graph rooted at `(repository, revision)`.

That's substantially tighter than the earlier general-purpose "arbitrary workspace graph" framing.

And amusingly, circular macro-repos become a fantastic architectural test. If the abstraction can represent relationships Git's recursive porcelain finds pathological without making the implementation pathological too, we've actually separated **repository graph** from **filesystem recursion**.

Yes. I was still making the graph too clever. **The cycle isn't pgit's problem. Materialization cost is.**

The key invariant is:

> **Once pgit has acquired a repository, encountering that repository again, anywhere and at any revision, should never require another network clone.**

So imagine branch `main` has:

A  
└── libs/B

but branch `feature` has:

A  
├── libs/C  
└── tools/D

Switch:

main → feature → main → feature

Naive recursive-submodule behavior can repeatedly create/remove/acquire working repositories as the branch-local `.gitmodules` and gitlinks change.

pgit instead has:

\~/.pgit/cache/  
	A.git  
	B.git  
	C.git  
	D.git

The workspace is ephemeral. **Repository acquisition is durable.**

So branch switching is roughly:

1. Let Git switch `A`.  
2. Inspect the resulting submodule declarations/gitlinks.  
3. For each required submodule, ensure its bare repo exists in the cache.  
4. If cached, materialize it entirely locally.  
5. If not cached, acquire it once, then materialize locally.  
6. Recurse using exactly the same mechanism.

And if `B → A → B → A ...`, who cares? From the cache's perspective those are just repeated requests:

need A → cached  
need B → cached  
need A → cached  
need B → cached  
...

pgit does **not** need to redefine Git's recursion semantics or impose some sophisticated graph model merely because the repository relationships are cyclic. If Git/the user asks for some horrible nested structure, pgit can happily produce the horrible nested structure. It just makes producing it cheap.

That suggests an even cleaner definition:

> **pgit virtualizes repository acquisition, not Git repositories.**

Or:

> **Git decides what repositories should exist where. pgit makes obtaining each repository effectively a local operation after its first acquisition.**

That's a stronger boundary.

### **And this clarifies what actually needs wrapping**

Not all of Git. Primarily anything capable of causing a repository to be acquired:

* `clone`  
* `submodule init`  
* `submodule update`  
* recursive submodule operations  
* branch/checkout/switch operations insofar as they change the required submodule set  
* possibly fetch/pull when recursive submodule behavior is requested

Everything downstream can remain aggressively normal Git.

It also gives us a very concrete tech-stack design criterion:

**Can we interpose on Git repository acquisition reliably while preserving Git semantics?**

That's the next part I'd design. Not an abstract workspace engine. We should enumerate the Git commands/flows that can cause acquisition, decide precisely what pgit wraps versus delegates unchanged, and then choose the implementation stack around *that boundary*.

Exactly. **pgit should recover and operationalize Git’s existing local-clone model**, rather than inventing a new storage system.

When cloning from a local path, Git bypasses transport and hard-links files under the object database where possible. `--shared` goes further by configuring object alternates, though that creates a dangerous lifetime dependency on the source repository’s object retention. [\[git-scm.com\]](https://git-scm.com/docs/git-clone)

So the safe core is:

remote  
  ↓ fetch  
\~/.pgit/cache/\<repository\>.git   	durable bare repository  
  ↓ git clone \--local  
workspace/path                    	ordinary independent Git clone

The materialization gets:

* its own refs, index, configuration, and working tree  
* hard-linked immutable object files where Git can use them  
* ordinary Git behavior  
* no permanent alternates dependency  
* no second network clone

This is effectively copy-on-write at Git-object granularity: existing object files are shared through hard links; newly created objects belong to the materialized repository.

For submodules, pgit replaces each remote acquisition with:

resolve submodule URL  
ensure corresponding bare cache exists  
fetch cache as necessary  
git clone \--local \<cached-bare-repo\> \<submodule-path\>  
checkout \<gitlink-commit\>

When switching branches:

1. Git checks out the selected superproject branch.  
2. pgit reconciles the branch-local submodule declarations and gitlinks.  
3. Newly required submodule paths are cloned from cached bare repositories.  
4. Submodules no longer present can be removed or parked.  
5. Returning to the earlier branch rematerializes them locally, with no network reacquisition.

Circular or arbitrarily nested macro-repos need no special semantic treatment. pgit follows whatever recursive materialization Git requests. Repeated repository identities merely hit the same bare cache again.

The project thesis becomes:

> **pgit wraps Git so every repository is acquired from its remote at most once, stored as a durable bare cache, and thereafter materialized through Git’s efficient local-clone mechanism, including recursively and branch-locally through submodules.**

And the implementation boundary is wonderfully narrow:

* shell out aggressively  
* canonicalize repository locators  
* maintain and lock bare caches  
* substitute local clones for remote clones  
* wrap recursive submodule initialization and updates  
* reconcile branch-local submodule layouts  
* leave each resulting repository as normal Git

That is not “pnpm implemented on top of Git” so much as **making Git’s neglected local object-sharing machinery the default acquisition layer for entire submodule forests**.

Yeah. I think the **mechanism is straightforward**. The dangerous parts are mostly semantic edge cases around making the cache transparent, not some deep Git implementation problem.

The strongest thing about it is that you're leaning on behavior Git explicitly already has: cloning from a local path defaults to local cloning, bypasses normal transport, and hard-links objects when possible. So pgit doesn't need to invent the clever storage primitive. [\[git-scm.com\]](https://git-scm.com/docs/git-clone.html)

My concerns, roughly ordered:

1. **Repository identity is the biggest design question.**  
    `git@github.com:x/foo.git`, `https://github.com/x/foo.git`, relative submodule URLs, mirrors, renamed repos, etc. may denote the same logical source. `.gitmodules` explicitly permits both absolute and relative URLs, with relative URLs resolved relative to the superproject's default remote. [\[git-scm.com\]](https://git-scm.com/docs/git-submodule.html), [\[git-scm.com\]](https://git-scm.com/docs/gitmodules.html)

    I'd probably have:

   * canonical pgit cache identity  
   * one or more known remote locators  
   * URL-resolution kept distinct from identity  
2. **Don't use `--shared` as the basic primitive.**  
    Ordinary local cloning gets the hardlink optimization. `--shared` instead creates an alternates dependency, and Git explicitly warns that garbage collection in the source can make the dependent repository corrupt. [\[git-scm.com\]](https://git-scm.com/docs/git-clone.html)

    So I'd start with boring: `git clone <local-cache-path> <destination>`.

3. **Cache fetch concurrency needs locking.**  
    Ten agents encountering the same uncached submodule simultaneously should result in one initialization/fetch, not ten processes stomping the bare repo. Also, Git notes that local cloning itself can race with concurrent modification of the source. [\[git-scm.com\]](https://git-scm.com/docs/git-clone.html)

    That's probably solvable with a per-cache-entry lock and temp-directory \+ rename initialization.

4. **Don't accidentally change submodule semantics.**  
    `.gitmodules` contains more than URL/path. It can specify update strategy, branch tracking and recursive-fetch behavior, and local `.git/config` may override some of that. [\[git-scm.com\]](https://git-scm.com/docs/gitmodules.html)

    My instinct: pgit should replace **where acquisition comes from**, not reinterpret what `git submodule update` means.

5. **Branch-local submodule topology really is the payoff.**  
    Submodule identity/path/URL are committed through `.gitmodules`, while the gitlink records the expected child commit. So different superproject revisions can naturally describe different submodule layouts. [\[git-scm.com\]](https://git-scm.com/docs/git-submodule/2.9.5.html), [\[git-scm.com\]](https://git-scm.com/docs/gitmodules.html)

    pgit's answer should simply be: *whatever this revision wants, materialize it from the cache.*

6. **Dirty disappearing submodules need a policy.**  
    This is the one UX problem I'd be careful about. Suppose branch A contains `libs/foo`, I modify it, then switch to branch B where that submodule doesn't exist. pgit must not cheerfully destroy an uncommitted materialization.

    I'd make preservation conservative. Cache immutable repository data aggressively, but treat dirty working trees as user data.

7. **The cache should be disposable in principle.**  
    I'd try very hard for this invariant:

    Deleting `~/.pgit/cache` makes things slower, not broken.

    That's another argument for ordinary local clones rather than permanent alternates relationships.

8. **Don't build a database until forced.**  
    I suspect the initial implementation can derive an enormous amount from Git itself. The durable state may initially be almost nothing beyond:

   * cache location  
   * remote ↔ cache identity mapping  
   * locks  
   * perhaps acquisition metadata

### **Architecturally, I'd keep it almost stupid**

pgit \<git args...\>  
    	\|  
    	\+---- ordinary operation \----------\> git  
    	\|  
    	\+---- acquisition involved  
                	\|  
                	v  
          	ensure cache  
                	\|  
       	remote \-\> bare cache  
                	\|  
                	v  
      	Git local clone/update

The special sauce isn't an alternate Git model.

It's an **acquisition interposer**.

And submodules become particularly interesting because Git already has exactly the hook-shaped concept you need: `git submodule update` supports `--reference <repository>`, and an existing valid repository at a submodule path can be used without cloning it again. I'd examine whether existing Git plumbing lets pgit get most of the desired behavior by *steering* normal submodule commands toward the cache rather than implementing submodule traversal itself. [\[git-scm.com\]](https://git-scm.com/docs/git-submodule.html)

So yes: **I think this is suspiciously buildable.**

I'd resist every temptation from the earlier doc to make pgit a new Git abstraction layer. The crisp version is better:

> **pgit makes repository acquisition persistent and repository materialization cheap, then lets Git remain Git.**

The next useful design exercise is probably a **command interception matrix**: `clone`, `checkout/switch`, `pull`, `fetch`, `submodule init/update/sync/deinit`, recursive variants, and for each one identify exactly what pgit changes versus passes through untouched. That will expose whether this stays a 5k–10k LOC wrapper or whether there's a hidden dragon.


-----


Notes:

the location for all repos should go somewhere special, like ~/.pgit/<repo>.git as bare repos
* this provides a central location
* this is also an ideal folder for backups/archival
