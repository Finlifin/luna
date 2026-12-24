"""Check specialization diagnostics against the public consumer, without editing it."""
from pathlib import Path
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[2]
package = root / "tests/sql_kit"
src = package / "src/lib.fl"
luna = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else root / "target/release/luna"
cases = [
    ('sql.table { "items", id: sql.primary_key(?i64) }', "primary key cannot be nullable"),
    ('sql.table { "items", id: i64, sql.index { .missing } }', "unknown index column"),
    ('sql.Select { sql.from(users), sql.select { bio: profiles.col(.bio) } }', 'unknown projection source'),
    ('sql.Select { sql.from(users), sql.select { n: sql.count(), id: users.col(.id) } }', 'projection requires a grouping key'),
    ('sql.Select { sql.from(users), sql.select { n: sql.sum(users.col(.name)) } }', 'numeric column required'),
    ('db.users.one { idd: 1 }', 'unknown SQL column'),
    ('db.users.one { id: "x" }', 'SQL column and value types disagree'),
    ('conn.one { i64, "SELECT :id", idx: 42 }', 'missing SQL parameter: id'),
    ('conn.one { i64, "SELECT 1", idx: 42 }', 'unused SQL parameter: idx'),
    ('conn.one { i64, "SELECT ?1", id: 42 }', 'use :name'),
]
with tempfile.TemporaryDirectory(dir=root / "target") as folder:
    overlay = Path(folder) / 'consumer.fl'
    for expr, message in cases:
        if expr.startswith(("sql.Select", "sql.table")):
            addition = f"\nconst Rejected = {expr}\n"
        else:
            addition = f'''
test {{
    var conn = sql.open(":memory:").unwrap();
    let db = conn.tables(App);
    let result = {expr}
}}
'''
        overlay.write_text(src.read_text() + addition)
        run = subprocess.run(
            [luna, 'test', package, '--sysroot', root / 'library',
             '--overlay', f'{src}={overlay}'], cwd=root, timeout=60,
            stderr=subprocess.STDOUT, stdout=subprocess.PIPE, text=True,
        )
        if run.returncode != 1 or message not in run.stdout:
            raise SystemExit(f'{expr} expected {message!r}\n{run.stdout}')
        print('rejected', expr)
