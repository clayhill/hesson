const root = document.documentElement;
root.classList.add("js");

// Syntax colours. Inferred types sit in <i> elements, which are left alone.
const rules = {
  hsn: [
    ["str", /"(?:\\.|#\{[^}]*\}|[^"\\])*"/],
    ["com", /#.*/],
    ["var", /@\w+/],
    ["kw", /\b(?:class|module|def|end|do|if|else|case|when|then|nil|self|include|extern|for|in|of|unless|return|yield|macro|puts|raise|rescue|attr_reader|attr_accessor)\b(?![?!:])/],
    ["con", /(?<!\w):[a-z]\w*|\b[A-Z]\w*/],
  ],
  rust: [
    ["str", /"(?:\\.|[^"\\])*"/],
    ["com", /\/\/.*/],
    ["kw", /\b(?:pub|struct|impl|fn|self|use|let|mut|for|in|if|match|return)\b/],
    ["con", /\b(?:[A-Z]\w*|i64)\b/],
  ],
};
for (const pre of document.querySelectorAll("pre[data-lang]")) {
  const list = rules[pre.dataset.lang];
  const all = new RegExp(list.map(([, r]) => `(${r.source})`).join("|"), "g");
  for (const node of [...pre.firstElementChild.childNodes]) {
    if (node.nodeType !== Node.TEXT_NODE) {
      const inner = document.createElement("span");
      inner.append(...node.childNodes);
      node.append(inner);
      continue;
    }
    const out = [];
    let at = 0;
    for (const m of node.data.matchAll(all)) {
      out.push(node.data.slice(at, m.index));
      const span = document.createElement("span");
      span.className = list[m.slice(1).findIndex((x) => x !== undefined)][0];
      span.textContent = m[0];
      out.push(span);
      at = m.index + m[0].length;
    }
    node.replaceWith(...out, node.data.slice(at));
  }
}

for (const box of document.querySelectorAll("[data-tabs]")) {
  const tabs = [...box.querySelectorAll("[role=tab]")];
  const pick = (tab) => {
    for (const t of tabs) {
      const on = t === tab;
      t.setAttribute("aria-selected", on);
      t.tabIndex = on ? 0 : -1;
      document.getElementById(t.getAttribute("aria-controls")).hidden = !on;
    }
  };
  tabs.forEach((tab, i) => {
    tab.addEventListener("click", () => pick(tab));
    tab.addEventListener("keydown", (e) => {
      const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
      if (!step) return;
      e.preventDefault();
      const next = tabs[(i + step + tabs.length) % tabs.length];
      pick(next);
      next.focus();
    });
  });
}

// Start with the code as written, then let the compiler's types appear once
const demo = document.querySelector(".demo");
const types = document.getElementById("types");
const show = () => demo.classList.toggle("untyped", !types.checked);
const source = document.getElementById("t-hsn");
types.addEventListener("change", () => {
  show();
  if (source.getAttribute("aria-selected") !== "true") source.click();
});
if (matchMedia("(prefers-reduced-motion: no-preference)").matches) {
  types.checked = false;
  show();
  const timer = setTimeout(() => { types.checked = true; show(); }, 1400);
  types.addEventListener("change", () => clearTimeout(timer), { once: true });
} else {
  types.checked = true;
}

for (const box of document.querySelectorAll(".command")) {
  const button = document.createElement("button");
  button.className = "copy";
  button.type = "button";
  button.textContent = "Copy";
  button.setAttribute("aria-live", "polite");
  button.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(box.querySelector("code").textContent);
      button.textContent = "Copied";
    } catch {
      getSelection().selectAllChildren(box.querySelector("code"));
      button.textContent = "Selected, press copy";
    }
    setTimeout(() => (button.textContent = "Copy"), 2000);
  });
  box.append(button);
}
