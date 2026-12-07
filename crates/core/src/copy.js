// The Copy button of an exported page's code blocks. Made here, so a page that runs no script has no dead button.
if (navigator.clipboard) {
  const icon = (shape) =>
    `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${shape}</svg>`;
  const copy = icon('<rect width="14" height="14" x="8" y="8" rx="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>');
  const done = icon('<circle cx="12" cy="12" r="10"/><path d="m9 12 2 2 4-4"/>');
  for (const block of document.querySelectorAll("div.code")) {
    const button = document.createElement("button");
    const show = (svg, label) => {
      button.innerHTML = svg;
      button.title = label;
      button.setAttribute("aria-label", label);
    };
    let timer;
    button.type = "button";
    show(copy, "Copy");
    button.addEventListener("click", () => {
      // As the Markdown view copies it: without the last line break.
      navigator.clipboard.writeText(block.querySelector("code").textContent.replace(/\n+$/, "")).then(() => {
        show(done, "Copied");
        clearTimeout(timer);
        timer = setTimeout(() => show(copy, "Copy"), 1500);
      });
    });
    block.append(button);
  }
}
