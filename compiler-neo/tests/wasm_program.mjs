// Validate the driver/fixtures/wave7/wasm_program.fl artifact produced by
// build --target=wasm32-unknown-unknown --backend=wasm --emit=wasm.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const module = new WebAssembly.Module(readFileSync(process.argv[2]));
assert.deepEqual(WebAssembly.Module.imports(module), []);
const api = new WebAssembly.Instance(module).exports;
assert.equal(api.main(), 42);
for (const x of [-4096, -7, 0, 14, 4096]) {
    assert.equal(api.add_seven(x), x + 7);
    assert.equal(api.twice(x), 2 * (x + 7));
}
assert.equal(api.word_bits(), 32);
assert.equal(api.unsigned_limit() >>> 0, 0xffffffff);
assert.equal(api.signed_minimum(), -0x80000000);
assert.equal(api.signed_maximum(), 0x7fffffff);
