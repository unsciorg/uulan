// Before the page is drawn, or it would flash in the other colours.
try {
  document.documentElement.dataset.theme = JSON.parse(localStorage.getItem('uulan.theme')) ?? 'system';
} catch {
  // As the system.
}
