# chrono_kit

Use `CivilDateTime.from_rfc3339(text)!` or `CivilDateTime.from_iso8601(text)!`
for a civil value that keeps its offset. Call `date.add_days(1)!` or
`date.with_offset(offset)!`, then `date.write_rfc3339(out)!` with a ByteWriter.
Use `.fractional_digits` and `.use_z_for_utc` to override formatting.
