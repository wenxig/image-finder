document.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.repeat || event.isComposing ||
        event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (!["1", "2", "3"].includes(event.key)) return;
    if (event.target.isContentEditable || event.target.closest?.("input, textarea, select")) return;

    const button = document.querySelector('button[aria-keyshortcuts="' + event.key + '"]');
    if (button) {
        event.preventDefault();
        button.click();
    }
});
