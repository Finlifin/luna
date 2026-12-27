# web_kit

Register ordinary functions on a Router. The handler receives a request and a
response writer. Return true to allow HTTP keep-alive, or false to close.

```flurry
use web_kit.{Router, RequestCtx, ResponseWriter, WebErr}
use builtin.AsyncRuntimeOps;

fn user(req: *RequestCtx, rw: *ResponseWriter) -> #AsyncRuntimeOps !WebErr bool {
    let id = req.parse(u64, "id")!;
    return error WebErr.BadRequest while id == 0u64;
    rw.send_text(200u16, "ok")#!;
    true
}

var router = Router.new();
router.add(.get, "/users/:id", user)!;
let served = router.ref.serve_connection(reactor_ctx, stream.ref)#;
```

Use `serve_with` to wrap each matched handler in middleware. The callback
receives the request, writer and next handler. See the loopback test in
[src/tests.fl](src/tests.fl) for JSON, metrics, pipelining and SSE.

- Patterns must be absolute compile-time strings. Use `:name` for one segment
  and `*name` for a nonempty trailing path. Each name must be unique.
- The most specific complete match for the requested method wins, preferring
  literals, then parameters, then wildcards. A duplicate method and shape
  yields `RouteErr.Duplicate` even if the capture names differ.
- `req.param("id")` borrows the raw capture without the query string.
  `req.parse(u64, "id")` uses FromStr. `req.json(Payload)` uses JsonDecode.
  Propagating BadRequest before sending a response yields HTTP 400 and closes
  the connection. Other handler errors stop the connection.
- For explicit numeric dispatch, use RadixRouter and serve_http1_connection.
  Check the result of add_route and migrate indexed captures to names.
