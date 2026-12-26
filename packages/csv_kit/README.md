# csv_kit

```flurry
struct Student { pub name: String, pub age: u16, pub mark: ?i32 }
var reader = csv.rows(Student, input)!;
while (reader.ref.next()!) is student? do {
    writer.write_row(student.ref, out)!;
}
```

Headers are resolved once. Duplicate headers and missing mapped columns
are errors. Extra named columns are skipped. Without headers, fields follow
declaration order. A row must have the same width as the header or schema.
Errors stop iteration. InvalidValue carries a one-based record start line
and input column. Empty cells become null for optional fields.

Use `from_str(Student, input)!` to collect rows, or `CsvWriter.write_header`
and `write_row` for incremental output. Cells use FromStr or Cell on input
and Display on output. The typed convenience layer uses default storage.
