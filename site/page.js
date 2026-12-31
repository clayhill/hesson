// Syntax colours for the examples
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
