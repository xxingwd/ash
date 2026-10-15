(() => {
  const key = "ash.color-scheme";
  const media = window.matchMedia("(prefers-color-scheme: dark)");
  const valid = (value) => ["system", "light", "dark"].includes(value) ? value : "system";
  let preference = "system";
  try { preference = valid(localStorage.getItem(key)); } catch { /* Storage can be unavailable. */ }
  function apply() {
    const theme = preference === "system" ? (media.matches ? "dark" : "light") : preference;
    document.documentElement.dataset.theme = theme;
    document.documentElement.style.colorScheme = theme;
    document.documentElement.dataset.themePreference = preference;
    window.dispatchEvent(new Event("ash-theme-change"));
  }
  media.addEventListener("change", apply);
  window.addEventListener("storage", (event) => {
    if (event.key === key || event.key === null) { preference = valid(event.newValue); apply(); }
  });
  window.addEventListener("ash-set-theme", (event) => {
    preference = valid(event.detail);
    try { localStorage.setItem(key, preference); } catch { /* The preference still applies this visit. */ }
    apply();
  });
  apply();
})();
