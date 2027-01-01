// Checks site/hesson.wasm with the programs on the page, in the way the page does.
import { readFileSync } from "node:fs";

const site = new URL("../site/", import.meta.url);
const wasm = await WebAssembly.compile(readFileSync(new URL("hesson.wasm", site)));
const page = readFileSync(new URL("play.html", site), "utf8");
const data = JSON.parse(page.match(/<script id="data"[^>]*>(.*)<\/script>/)[1]);

async function check(code) {
  const { exports: m } = await WebAssembly.instantiate(wasm, {});
  const text = new TextEncoder().encode(code);
  const at = m.room(text.length);
  new Uint8Array(m.memory.buffer, at, text.length).set(text);
  const out = m.check(at, text.length);
  const length = new DataView(m.memory.buffer).getUint32(out, true);
  return JSON.parse(new TextDecoder().decode(new Uint8Array(m.memory.buffer, out + 4, length)));
}

for (const [name, code] of [["the first program", data.code], ...data.examples]) {
  const begin = performance.now();
  const answer = await check(code);
  if (answer.error || !answer.lines.length) throw new Error(`${name}: ${answer.error}`);
  console.log(`${name}: ${answer.lines.length} lines, ${Math.round(performance.now() - begin)} ms`);
}
const wrong = await check("puts 1\nputs 2.upcase\n");
if (wrong.line !== 1 || !wrong.error.includes("undefined method `upcase` for Int")) throw new Error(JSON.stringify(wrong));
console.log("an error is found");
