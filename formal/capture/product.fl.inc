-- Only a single text section with no relocations can be matched directly.
fn neo_product(p: *CguProduct) {
    p.payload match {
        .native_sections { sections, relocs, debug_bytes: _ } => {
            std.fmt.eprintln("NEO product {} {}", sections.len(), relocs.len());
            for i in 0usize..sections.len() {
                let section = sections[i];
                std.fmt.eprintln("NEO section {} {}", i, section.bytes.len());
                for j in 0usize..section.bytes.len() {
                    std.fmt.eprintln("NEO byte {}", section.bytes.get(j).unwrap());
                }
            }
        },
        _ => std.fmt.eprintln("NEO unsupported"),
    }
    std.fmt.eprintln("NEO end");
}
