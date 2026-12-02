(() => {
  const STORAGE_KEY = "gitscope-demo-theme";
  const THEME_GROUPS = [
    {
      label: "Auto",
      options: [{ id: "system", label: "System" }],
    },
    {
      label: "Dark",
      options: [
        { id: "dark", label: "Midnight" },
        { id: "synthwave", label: "Synthwave" },
        { id: "cyberAmber", label: "Cyber Amber" },
        { id: "nordic", label: "Nordic Frost" },
        { id: "emerald", label: "Forest Canopy" },
        { id: "crimson", label: "Volcanic" },
        { id: "highContrast", label: "High Contrast" },
      ],
    },
    {
      label: "Light",
      options: [
        { id: "light", label: "Daylight" },
        { id: "warm", label: "Warm Paper" },
        { id: "sakura", label: "Sakura" },
        { id: "oceanic", label: "Oceanic" },
        { id: "solarized", label: "Solarized Light" },
        { id: "lavender", label: "Lavender" },
      ],
    },
  ];

  const LIGHT_THEMES = new Set([
    "light",
    "warm",
    "sakura",
    "oceanic",
    "solarized",
    "lavender",
  ]);

  function applyTheme(themeId) {
    const root = document.documentElement;
    if (!themeId || themeId === "system") {
      root.removeAttribute("data-theme");
      root.style.colorScheme = "";
    } else {
      root.setAttribute("data-theme", themeId);
      root.style.colorScheme = LIGHT_THEMES.has(themeId) ? "light" : "dark";
    }
  }

  function initialTheme() {
    try {
      const saved = window.localStorage.getItem(STORAGE_KEY);
      if (saved) return saved;
    } catch {
      // Ignore storage restrictions on file:// or private mode
    }
    return (
      document.documentElement.getAttribute("data-default-theme") ||
      document.documentElement.getAttribute("data-theme") ||
      "system"
    );
  }

  const active = initialTheme();
  applyTheme(active);

  function bindSwitcher() {
    const select = document.getElementById("demo-theme-select");
    if (!select) return;

    if (select.options.length === 0) {
      for (const group of THEME_GROUPS) {
        const optgroup = document.createElement("optgroup");
        optgroup.label = group.label;
        for (const opt of group.options) {
          const el = document.createElement("option");
          el.value = opt.id;
          el.textContent = opt.label;
          optgroup.appendChild(el);
        }
        select.appendChild(optgroup);
      }
    }

    select.value = active;
    select.addEventListener("change", () => {
      const next = select.value;
      applyTheme(next);
      try {
        window.localStorage.setItem(STORAGE_KEY, next);
      } catch {
        // Ignore storage errors
      }
    });
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", bindSwitcher, { once: true });
  } else {
    bindSwitcher();
  }
})();
