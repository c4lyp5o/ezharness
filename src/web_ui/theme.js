"use strict";

// Run before the stylesheet so a saved light theme is in effect at first paint.
let light = false;
try {
  light = localStorage.getItem("ez.theme") === "light";
} catch {
  // A restricted browser still supports switching themes in the current page.
}
const rootTheme = document.documentElement;
rootTheme.dataset.theme = light ? "light" : "dark";

document.addEventListener("DOMContentLoaded", () => {
  const control = document.getElementById("theme-toggle");
  const label = () => {
    control.setAttribute("aria-pressed", String(light));
    control.title = light ? "Switch to dark theme" : "Switch to light theme";
  };
  label();
  control.addEventListener("click", () => {
    light = !light;
    rootTheme.dataset.theme = light ? "light" : "dark";
    label();
    try {
      localStorage.setItem("ez.theme", rootTheme.dataset.theme);
    } catch {
      // The theme has already changed for this page.
    }
  });
});
