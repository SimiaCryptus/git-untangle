# Code Review Sessions

GitScope supports named code review sessions that let you select exact code spans and attach review comments stored natively as Git notes under `refs/notes/review/<name>.json`. Review comments render inline across all file source and diff views in both **History** and **Working files**.

## Feature Overview

### Named Review Sessions

- **Start a session**: Click **Review** in the top bar to open the **Review sessions** modal, enter a session name (for example `security-audit`), and click **Start review**.
- **Session naming rules**:
  - Names may contain ASCII letters, digits, hyphens (`-`), underscores (`_`), and dots (`.`).
  - Names cannot start or end with `.`, contain `..`, or end with `.lock`.
  - Optional prefixes (`refs/notes/review/`, `review/`) and the `.json` suffix are normalized automatically so `<name>` maps cleanly to `refs/notes/review/<name>.json`.
- **Resume / switch / end**:
  - Existing sessions discovered under `refs/notes/review/*.json` appear in the **Review sessions** modal with their ref path and total comment count.
  - Only one session is active at a time per workspace (persisted in `sessionStorage` under `gitscope:review:<workspaceId>`).
  - Ending a session returns editors to read-only review display without deleting any notes.
- **Jump to comments**: The **Review sessions** modal lists comments (filtered to the active session when one is active, or all sessions otherwise). Clicking any entry navigates directly to that commit and file in **History**.

### Selecting Code Spans & Annotating

When a review session is active:

1. Select any non-empty code span in a file source view or on either side (`original` or `modified`) of a diff view.
2. A selection bar appears above the editor showing the span (e.g. `Selected L12:5–L14:22 (modified)`) and an **Add review comment** button.
   - You can also trigger annotation via the Monaco context menu (**Add Review Comment**) or keyboard shortcut (`Ctrl+Shift+M` / `Cmd+Shift+M`), which falls back to the current cursor line if no text is selected.
3. Enter your comment in the inline composer and click **Save comment** (or press `Ctrl+Enter` / `Cmd+Enter`).
4. Existing comments belonging to the active session include inline **Edit** and **Delete** actions directly on their comment cards.

### Rendering Across All Source and Diff Views

Every file source and diff editor renders matching review comments with:

- **Span highlights**: The exact `[startLine:startColumn, endLine:endColumn]` range is highlighted in the editor with a hover tooltip showing session, span, author, and body.
- **Gutter markers**: Annotated lines display a vertical accent bar in the line decorations margin.
- **Inline comment threads**: Comments ending on the same line are grouped into an interactive card rendered directly below `endLine` via Monaco ViewZones + a synced overlay. Clicking the span badge (`L12:5–L14:22`) scrolls to and selects the annotated range.

| View                                   | Commit OID Matched                                         | Side Behavior                                                                                                                                                                 |
| -------------------------------------- | ---------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **History → Diff** (single commit)     | Selected commit OID (and parent commit OID for `original`) | `side: "original"` renders on the left pane; `side: "modified"` renders on the right pane. Comments from the parent commit (`side: "modified"`) also appear on the left pane. |
| **History → Diff** (branch comparison) | Compare tip OID (`compareOid`) and merge-base / base OID   | Same two-pane mapping as single-commit diff.                                                                                                                                  |
| **History → File**                     | Selected commit OID (or `compareOid` in branch comparison) | Renders `side !== "original"` comments for the active file.                                                                                                                   |
| **Working files → Source**             | `HEAD` (`snapshot.head`)                                   | Renders `side !== "original"` comments for the active file.                                                                                                                   |
| **Working files → Diff**               | `HEAD` (`snapshot.head`)                                   | `side: "original"` renders on the `HEAD` (left) pane; `side: "modified"` renders on the working tree (right) pane.                                                            |
| **Commit Inspector → Notes**           | Selected commit OID                                        | Displays the raw `refs/notes/review/<name>.json` note alongside any other Git notes attached to the commit.                                                                   |

**Session visibility**:

- When a review session is **active**, editors show comments for that active session (editable/deletable).
- When **no review session is active**, editors show saved comments from all `refs/notes/review/*.json` sessions in read-only mode, each tagged with its session name.

## Git Storage Format

Review data is stored using standard Git notes (`isomorphic-git` `addNote` / `readNote` / `listNotes` / `listRefs`):

- **Ref name**: `refs/notes/review/<name>.json`
- **Target object**: Commit OID (`40`-character SHA-1)
- **Initialization**: Starting a new session creates an initial empty note payload on `HEAD` (requiring at least one commit in the repository) so the session is immediately discoverable and preserved across reloads and ZIP backups.
- **CLI / Terminal inspection**:
  ```sh
  git notes --ref=refs/notes/review/<name>.json show HEAD
  ```
- **Portability**: Because comments live inside `.git/refs/notes/review/` and standard Git object storage, they are automatically included in workspace ZIP exports/imports and work identically on both IndexedDB and local folder (`File System Access`) backends.

## Review Notes JSON Schema

Each note blob stored at `refs/notes/review/<name>.json` for a given commit OID is UTF-8 pretty-printed JSON conforming to `ReviewSessionNotePayload`.

### TypeScript Definitions

```ts
export type ReviewCommentSide = 'original' | 'modified';

export type ReviewComment = {
  /** Unique identifier (UUID v4) for this comment within the session. */
  id: string;
  /** Normalized review session name (matches `<name>` in `refs/notes/review/<name>.json`). */
  session: string;
  /** Full 40-character commit OID to which this review note is attached. */
  commitOid: string;
  /** Repository-relative POSIX file path (e.g. "src/engine.ts"). */
  path: string;
  /** 1-based inclusive starting line number. */
  startLine: number;
  /** 1-based inclusive starting column number. */
  startColumn: number;
  /** 1-based inclusive ending line number (>= startLine). */
  endLine: number;
  /** 1-based inclusive ending column number. */
  endColumn: number;
  /** Diff pane side ("original" = before/left, "modified" = after/right or single-pane source). */
  side: ReviewCommentSide;
  /** Optional excerpt of the selected code span (truncated to 400 characters when saved). */
  selectedText?: string;
  /** Non-empty reviewer comment body. */
  body: string;
  /** Author display name recorded when the comment was created. */
  author: string;
  /** Creation timestamp in Unix epoch milliseconds. */
  createdAt: number;
  /** Optional last-edit timestamp in Unix epoch milliseconds. */
  updatedAt?: number;
};

export type ReviewSessionNotePayload = {
  /** Schema version; currently always 1. */
  version: 1;
  /** Normalized review session name. */
  session: string;
  /** Full 40-character commit OID targeted by this note blob. */
  commitOid: string;
  /** Ordered list of review comments attached to `commitOid` in this session. */
  comments: ReviewComment[];
};
```

### Field Reference

#### `ReviewSessionNotePayload`

| Field       | Type              | Required | Description                                                                                            |
| ----------- | ----------------- | -------- | ------------------------------------------------------------------------------------------------------ |
| `version`   | `1`               | Yes      | Schema version number.                                                                                 |
| `session`   | `string`          | Yes      | Normalized session name (`[a-zA-Z0-9._-]+`).                                                           |
| `commitOid` | `string`          | Yes      | Full commit SHA-1 that this Git note annotates.                                                        |
| `comments`  | `ReviewComment[]` | Yes      | Array of comments for this commit in this session (may be `[]` for an initialized or emptied session). |

#### `ReviewComment`

| Field          | Type                       | Required | Constraints / Notes                                                                                                         |
| -------------- | -------------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------- |
| `id`           | `string`                   | Yes      | Generated with `crypto.randomUUID()`. Fallback synthetic ID generated on parse if omitted in hand-edited notes.             |
| `session`      | `string`                   | Yes      | Falls back to the note ref's `<name>` if omitted during parsing.                                                            |
| `commitOid`    | `string`                   | Yes      | Falls back to the Git note's target OID if omitted during parsing.                                                          |
| `path`         | `string`                   | Yes      | Non-empty repository-relative path. Entries without a valid `path` or `body` are ignored by the parser.                     |
| `startLine`    | `number`                   | Yes      | Integer `>= 1`. Clamped to the file's line count at render time.                                                            |
| `startColumn`  | `number`                   | Yes      | Integer `>= 1`. Clamped to the line's max column at render time.                                                            |
| `endLine`      | `number`                   | Yes      | Integer `>= startLine`. Clamped to the file's line count at render time.                                                    |
| `endColumn`    | `number`                   | Yes      | Integer `>= 1`. If `startLine === endLine` and `endColumn <= startColumn`, expanded to at least 1 character at render time. |
| `side`         | `"original" \| "modified"` | Yes      | Defaults to `"modified"` if missing or unrecognized during parsing.                                                         |
| `selectedText` | `string`                   | No       | Captured code excerpt, capped at 400 characters on write.                                                                   |
| `body`         | `string`                   | Yes      | Trimmed non-empty comment text.                                                                                             |
| `author`       | `string`                   | Yes      | Defaults to `"GitScope User"`.                                                                                              |
| `createdAt`    | `number`                   | Yes      | Epoch milliseconds (`Date.now()`).                                                                                          |
| `updatedAt`    | `number`                   | No       | Set to `Date.now()` whenever the comment body is edited.                                                                    |

### Example Note JSON

Stored at `refs/notes/review/security-audit.json` on commit `80a12a2f4b8c1d0e9a7b6c5d4e3f2a1b0c9d8e7f`:

```json
{
  "version": 1,
  "session": "security-audit",
  "commitOid": "80a12a2f4b8c1d0e9a7b6c5d4e3f2a1b0c9d8e7f",
  "comments": [
    {
      "id": "c7b8e1f2-4a9d-4d6e-9b1c-2f3e4d5c6b7a",
      "session": "security-audit",
      "commitOid": "80a12a2f4b8c1d0e9a7b6c5d4e3f2a1b0c9d8e7f",
      "path": "src/config.ts",
      "startLine": 1,
      "startColumn": 1,
      "endLine": 3,
      "endColumn": 2,
      "side": "modified",
      "selectedText": "export const config = {\n  theme: \"light\",\n};",
      "body": "Verify default theme fallback when user preference is unset.",
      "author": "GitScope User",
      "createdAt": 1795911571000
    }
  ]
}
```

## Architecture & Key Files

- **`src/types.ts`**: Shared TypeScript definitions (`ReviewComment`, `ReviewSessionNotePayload`, `ReviewSessionSummary`, `ReviewData`).
- **`src/review.ts`**: Session name validation (`normalizeReviewSessionName`), ref construction (`reviewSessionRef`), JSON parsing/serialization, span formatting, and source/diff comment filtering.
- **`src/engine.ts` & `src/git.worker.ts`**: Worker RPC methods:
  - `listReviews()` _(read-only)_ — enumerates `refs/notes/review/*.json` and loads all sessions and comments.
  - `startReviewSession(name)` — validates `<name>` and ensures `refs/notes/review/<name>.json` exists on `HEAD`.
  - `addReviewComment(input)` — appends a comment to the target commit's note JSON.
  - `updateReviewComment(input)` — updates a comment's `body` and sets `updatedAt`.
  - `deleteReviewComment(input)` — removes a comment while preserving the session note.
- **`src/reviewEditor.ts`**: `ReviewCommentsLayer` (Monaco span decorations, gutter markers, ViewZones, and interactive inline comment cards) and `extractSelectionDraft`.
- **`src/Editor.tsx`**: `Code` and `Diff` components with selection tracking, `Add review comment` action bar, Monaco context-menu/shortcut action, and inline composer.
- **`src/store.ts`, `src/main.tsx`, `src/Panels.tsx`**: Global review state, topbar controls, active session banner, review sessions modal, and History / Working files editor integration.

### Field Reference

#### `ReviewSessionNotePayload`

| Field       | Type              | Required | Description                                                                                            |
| ----------- | ----------------- | -------- | ------------------------------------------------------------------------------------------------------ |
| `version`   | `1`               | Yes      | Schema version number.                                                                                 |
| `session`   | `string`          | Yes      | Normalized session name (`[a-zA-Z0-9._-]+`).                                                           |
| `commitOid` | `string`          | Yes      | Full commit SHA-1 that this Git note annotates.                                                        |
| `comments`  | `ReviewComment[]` | Yes      | Array of comments for this commit in this session (may be `[]` for an initialized or emptied session). |

#### `ReviewComment`

| Field          | Type                       | Required | Constraints / Notes                                                                                                         |
| -------------- | -------------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------- |
| `id`           | `string`                   | Yes      | Generated with `crypto.randomUUID()`. Fallback synthetic ID generated on parse if omitted in hand-edited notes.             |
| `session`      | `string`                   | Yes      | Falls back to the note ref's `<name>` if omitted during parsing.                                                            |
| `commitOid`    | `string`                   | Yes      | Falls back to the Git note's target OID if omitted during parsing.                                                          |
| `path`         | `string`                   | Yes      | Non-empty repository-relative path. Entries without a valid `path` or `body` are ignored by the parser.                     |
| `startLine`    | `number`                   | Yes      | Integer `>= 1`. Clamped to the file's line count at render time.                                                            |
| `startColumn`  | `number`                   | Yes      | Integer `>= 1`. Clamped to the line's max column at render time.                                                            |
| `endLine`      | `number`                   | Yes      | Integer `>= startLine`. Clamped to the file's line count at render time.                                                    |
| `endColumn`    | `number`                   | Yes      | Integer `>= 1`. If `startLine === endLine` and `endColumn <= startColumn`, expanded to at least 1 character at render time. |
| `side`         | `"original" \| "modified"` | Yes      | Defaults to `"modified"` if missing or unrecognized during parsing.                                                         |
| `selectedText` | `string`                   | No       | Captured code excerpt, capped at 400 characters on write.                                                                   |
| `body`         | `string`                   | Yes      | Trimmed non-empty comment text.                                                                                             |
| `author`       | `string`                   | Yes      | Defaults to `"GitScope User"`.                                                                                              |
| `createdAt`    | `number`                   | Yes      | Epoch milliseconds (`Date.now()`).                                                                                          |
| `updatedAt`    | `number`                   | No       | Set to `Date.now()` whenever the comment body is edited.                                                                    |

### Example Note JSON

Stored at `refs/notes/review/security-audit.json` on commit `80a12a2f4b8c1d0e9a7b6c5d4e3f2a1b0c9d8e7f`:

```json
{
  "version": 1,
  "session": "security-audit",
  "commitOid": "80a12a2f4b8c1d0e9a7b6c5d4e3f2a1b0c9d8e7f",
  "comments": [
    {
      "id": "c7b8e1f2-4a9d-4d6e-9b1c-2f3e4d5c6b7a",
      "session": "security-audit",
      "commitOid": "80a12a2f4b8c1d0e9a7b6c5d4e3f2a1b0c9d8e7f",
      "path": "src/config.ts",
      "startLine": 1,
      "startColumn": 1,
      "endLine": 3,
      "endColumn": 2,
      "side": "modified",
      "selectedText": "export const config = {\n  theme: \"light\",\n};",
      "body": "Verify default theme fallback when user preference is unset.",
      "author": "GitScope User",
      "createdAt": 1795911571000
    }
  ]
}
```

## Architecture & Key Files

- **`src/types.ts`**: Shared TypeScript definitions (`ReviewComment`, `ReviewSessionNotePayload`, `ReviewSessionSummary`, `ReviewData`).
- **`src/review.ts`**: Session name validation (`normalizeReviewSessionName`), ref construction (`reviewSessionRef`), JSON parsing/serialization, span formatting, and source/diff comment filtering.
- **`src/engine.ts` & `src/git.worker.ts`**: Worker RPC methods:
  - `listReviews()` _(read-only)_ — enumerates `refs/notes/review/*.json` and loads all sessions and comments.
  - `startReviewSession(name)` — validates `<name>` and ensures `refs/notes/review/<name>.json` exists on `HEAD`.
  - `addReviewComment(input)` — appends a comment to the target commit's note JSON.
  - `updateReviewComment(input)` — updates a comment's `body` and sets `updatedAt`.
  - `deleteReviewComment(input)` — removes a comment while preserving the session note.
- **`src/reviewEditor.ts`**: `ReviewCommentsLayer` (Monaco span decorations, gutter markers, ViewZones, and interactive inline comment cards) and `extractSelectionDraft`.
- **`src/Editor.tsx`**: `Code` and `Diff` components with selection tracking, `Add review comment` action bar, Monaco context-menu/shortcut action, and inline composer.
- **`src/store.ts`, `src/main.tsx`, `src/Panels.tsx`**: Global review state, topbar controls, active session banner, review sessions modal, and History / Working files editor integration.
