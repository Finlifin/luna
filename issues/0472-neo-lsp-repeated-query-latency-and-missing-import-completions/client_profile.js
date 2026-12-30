// Replay one synthetic semantic token response through the checkout's parser.
// This measures assembly and JSON decoding only, without rendering or a server.
const { LspClient } = require("../../eco/vscode-flurry/src/lsp_client");
const { performance } = require("node:perf_hooks");
const tokens = 281420;
const body = Buffer.from('{"jsonrpc":"2.0","id":1,"result":{"data":[' +
  "0,1,3,4,0,".repeat(tokens - 1) + "0,1,3,4,0]}}");
const raw = Buffer.concat([Buffer.from("Content-Length: " + body.length + "\r\n\r\n"), body]);
for (const size of [65536, 8192, 4096]) {
  const times = [];
  for (let trial = 0; trial < 7; trial++) {
    const client = new LspClient({});
    let count = 0;
    client._dispatchMessage = (msg) => { count += msg.result.data.length; };
    const start = performance.now();
    for (let i = 0; i < raw.length; i += size) {
      client._onStdoutData(raw.subarray(i, i + size));
    }
    times.push(performance.now() - start);
    if (count !== tokens * 5) throw new Error("truncated response");
  }
  times.sort((a, b) => a - b);
  console.log(body.length, "body B", size, "chunk B", times[3].toFixed(2), "median ms");
}
