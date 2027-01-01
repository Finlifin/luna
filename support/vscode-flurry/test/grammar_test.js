"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const onig = require("vscode-oniguruma");
const tm = require("vscode-textmate");

const CHAR = "string.quoted.single.char.flurry";
const STRING = "string.quoted.double.flurry";
const RAW = "string.quoted.other.raw.flurry";
const ESCAPE = "constant.character.escape.flurry";

async function main() {
  await onig.loadWASM(fs.readFileSync(require.resolve("vscode-oniguruma/release/onig.wasm")));
  const { scopeName, path: file } = require("../package.json").contributes.grammars[0];
  const grammarPath = path.resolve(__dirname, "..", file);
  const registry = new tm.Registry({
    onigLib: Promise.resolve(onig),
    loadGrammar: async scope => scope === scopeName
      ? tm.parseRawGrammar(fs.readFileSync(grammarPath, "utf8"), grammarPath)
      : null,
  });
  const grammar = await registry.loadGrammar(scopeName);

  // Carry the editor's rule stack across lines. A stray string opener must
  // not absorb the following statement, even when it contains another quote.
  function tokenize(...lines) {
    let state = tm.INITIAL;
    const tokens = [];
    for (const line of [...lines, 'let after = "ok";']) {
      const result = grammar.tokenizeLine(line, state);
      state = result.ruleStack;
      for (const { startIndex, endIndex, scopes } of result.tokens) {
        tokens.push({ text: line.slice(startIndex, endIndex), scopes });
      }
    }
    const scoped = scope => tokens.filter(t => t.scopes.includes(scope)).map(t => t.text);
    assert.equal(scoped("keyword.declaration.flurry").at(-1), "let", lines.join("\n"));
    assert.equal(scoped(STRING).at(-2), "ok");
    assert.equal(state.depth, 1);
    return scoped;
  }

  for (const body of [
    "a", "中", "🦀", " ", '"', "{", "}", "$", "\\'", '\\"', "\\\\",
    "\\n", "\\r", "\\t", "\\0", "\\$", "\\x{22}", "\\x{10FFFF}",
  ]) {
    const literal = "'" + body + "'";
    const scoped = tokenize("const c = " + literal + "; return c;");
    assert.equal(scoped(CHAR).join(""), literal);
    assert.deepEqual(scoped(body.startsWith("\\") ? ESCAPE : "constant.character.flurry"), [body]);
    assert.deepEqual(scoped("keyword.control.flurry"), ["return"]);
    assert.equal(scoped(STRING).join(""), '"ok"');
  }

  const views = tokenize("value'a'type, 'b''tag_name, 0b'1', 'c'u8, ptr.*'old");
  assert.deepEqual(views("keyword.other.view.flurry"), ["a", "type", "tag_name", "old"]);
  assert.deepEqual(views("constant.numeric.bitvec.flurry"), ["0b'1'"]);
  assert.equal(views(CHAR).join(""), "'b''c'");
  for (const bad of ["''", "'ab'", "'\\u{22}'", "'\\x{1234567}'", "'\\x{a_b}'"]) {
    assert.deepEqual(tokenize(bad)(CHAR), []);
  }
  assert.equal(tokenize('const s = "unclosed', "const c = '\"';")(CHAR).join(""), "'\"'");
  assert.deepEqual(tokenize("-- '\"'", "{- 'x' -}", '"text \'x\'"')(CHAR), []);

  // Keep the intermediate keystrokes inside a string token for VS Code's
  // autoClosingPairs.notIn, then distinguish a complete char from a string.
  for (const partial of ["'", "'\""]) {
    const editing = tokenize("self.save(" + partial + ", text); return;");
    assert.deepEqual(editing("string.quoted.single.incomplete.flurry"), [partial]);
    assert.deepEqual(editing("keyword.control.flurry"), ["return"]);
  }
  const pairs = tokenize(`'"' => "\\\"\\\"",`, `'\\'' => "''",`);
  assert.deepEqual(pairs("constant.character.flurry"), ['"']);
  assert.deepEqual(pairs(ESCAPE), ['\\"', '\\"', "\\'"]);
  assert.deepEqual(pairs("keyword.operator.arrow.flurry"), ["=>", "=>"]);

  const macros = tokenize(
    "define quoted 1 { $0 == '\"' }",
    "$quoted 'a'",
    "define pair(x) { ($x, 'b') }",
    "@mod.apply($pair('\"'))",
    "@mod.block { {{ '🦀' }} }"
  );
  assert.equal(macros(CHAR).join(""), "'\"''a''b''\"''🦀'");
  assert.deepEqual(macros("variable.parameter.macro.flurry"), ["0"]);

  const interpolation = tokenize(
    'const s = "${@m {',
    "  {{ '}' }} {- } -}",
    "} == '\"'} tail\";"
  );
  assert.equal(interpolation(CHAR).join(""), "'}''\"'");
  assert.deepEqual(interpolation("punctuation.section.interpolation.end.flurry"), ["}"]);
  assert.ok(interpolation(STRING).includes(" tail"));

  for (const name of ["raw", "raw_aligned", "builtin.str.raw", "builtin.str.raw_aligned"]) {
    const raw = tokenize("@" + name + " {", '  { " } \'a\' ${x} --', "}; const c = '\"';");
    assert.ok(raw(RAW).join("").includes('{ " } \'a\' ${x} --'));
    assert.equal(raw(CHAR).join(""), "'\"'");
    assert.deepEqual(raw("meta.interpolation.flurry"), []);
  }

  registry.dispose();
  console.log("[grammar_test] Flurry TextMate tokenization passed");
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
