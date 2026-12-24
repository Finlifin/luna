# json_kit

## Read a document

`parse_json` owns the decoded text. `parse_json_borrowed` borrows clean
strings from the input and stores decoded escapes in its own slab. Both
return documents with the same read-only navigation API.

```flurry
use json_kit.{parse_json, parse_json_borrowed}

let doc = parse_json_borrowed("{\"users\":[{\"id\":7,\"name\":\"Ada\"}]}").unwrap();
let users = doc.root().get("users");
let name = users.at(0usize).get("name").as_str();
let id = doc.at_pointer("/users/0/id").unwrap().as_i64();

for user in users.values() {
    for (key, value) in user.entries() {
        -- Process each key and value in input order.
        let _ = (key, value.kind());
    }
}
```

Views borrow the document. Keep the input alive as well for a borrowed
document. Navigation and iteration allocate no memory.

- `get(key)` searches an object from the end. `at(index)` indexes an array.
  A missing key, wrong container or out-of-range index yields a missing
  view. Chaining preserves it. Use `is_missing()` and `is_null()` to
  distinguish absence from JSON null.
- `kind()` returns a `JsonKind`. `as_bool()`, `as_i64()`, `as_f64()` and
  `as_str()` return optional values. Integers also support `as_f64()`.
- `len()` returns the size of a container and null for other values.
  `values()` visits array elements or object values. Object `entries()`,
  `key_at(i)` and `value_at(i)` preserve duplicate keys in source order.
- `at_pointer(path)` resolves an RFC 6901 pointer from the root. The empty
  path selects the root. Use `~1` for a slash and `~0` for a tilde.
  A missing target yields a missing view. The error row retains `InvalidPointer`.
- `id()` returns the optional document-local handle for use with the
  existing node API. Use `root_id()` and `pointer()` for direct handle access.
