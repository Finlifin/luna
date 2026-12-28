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

## Nested typed values

With `derive Deserialize<.json>.use(from_json)`, decoding a field or array
element consumes one value directly from the JSON reader. The same applies
to `deserialize_json` with its configured depth limit and unknown-field
policy. A standalone document still checks UTF-8 and the end of input.

An explicit `CursorDeserialize` implementation takes precedence. A custom
document decoder can leave `try_deserialize_cursor` at its default and
receive the exact bytes of one value. A cursor implementation may return
`null` to decline only before consuming input. Errors propagate directly.

For arrays of structs, `from_json` can also fill several available slots
in one pass. An explicit `BatchDeserialize` takes precedence. A custom
cursor decoder keeps control of each element unless it also provides
batch decoding. A document decoder that declines `try_deserialize_batch`
must leave the cursor and all slots untouched.

A generated `Deserialize<.json>.deserialize` can return values containing
`CowStr` fields that point into the caller's bytes. Keep those bytes alive for
the lifetime of the result. Escapes may require separate storage for individual
strings even when other fields still borrow from the source.

## Owned string fields

Use `JsonString` for immutable text that must outlive the input. Its three
machine words hold up to `JsonString.inline_capacity()` decoded UTF-8 bytes
inline (23 bytes on a 64-bit target). Longer values own a single allocation
of the decoded size. Moving the value transfers ownership, and dropping it
releases the allocation through its allocator.

```flurry
use json_kit.{JsonString, from_json_str}

let label = from_json_str(JsonString, "\"north\"").unwrap();
let text = label.as_str();
```

`as_str()` borrows the value. Use `JsonString.from_str(text)` to make an
independent copy. Short identifiers and labels fit inline. For long, heavily
escaped fields the decoder measures the decoded length before filling the
owned buffer. Use `String` for mutable fields or `JsonStr` to borrow
unescaped text from the input.

## Diagnostics

`JsonErr` keeps its existing tags and implements `Display`. After a DOM
failure, call `err.diagnose(input)` with the same input and `.max_depth`
to get a `JsonDiagnostic`. For example, a missing colon in `{"a" 7}` gives
`unexpected JSON token at line 1, column 6 (byte 5), expected a colon`.

Typed decoding can capture a diagnostic at the point of failure.

```flurry
use json_kit.{JsonDiagnostic, from_json_str}

var issue: ?JsonDiagnostic = null;
let result = from_json_str(Vec<i64>, "[1,2,false]", .diagnostic = issue.ref);
```

`from_json_slice` accepts the same argument. The slot is written only on
failure. Initialize it to null before each call if you reuse it. Keep
matching the returned `DeserializeErr` for programmatic error handling.

- `message` describes the failure. `syntax` holds the scanner's optional
  JSON category, and `expected` describes the required token when known.
- `location` carries a zero-based byte `offset`, one-based `line` and
  Unicode scalar `column`, and the first byte at that position in `found`
  (null at EOF). CRLF counts as one line break.
- Syntax diagnosis replays the scanner on demand with a recursion limit
  of 512. For deeper inputs the report can omit the location. A typed
  mismatch uses the decoder cursor. A missing field can therefore point
  just past the object. A custom decoder may only expose the start of its
  input. `JsonDiagnostic.from_decode(input, err)` is also available after
  the fact, without the decoder cursor.
