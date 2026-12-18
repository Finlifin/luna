#!/usr/bin/env python3
"""Run development's unchanged Ariadne cases against diagnostic's public API.

Pass --cache target/release for builds with separate Cargo metadata. This
adapter changes only compilation flags and the spelling of Label construction.
It does not modify either renderer, the fixture inputs or any output bytes.
"""
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "development"))
import diagnostic_parity as parity


def metadata_flags(rust_flags):
    def flags(cache):
        args = rust_flags(cache)
        crate, path = args[1].split("=", 1)
        metadata = Path(path).with_suffix(".rmeta")
        if metadata.exists():
            args.extend(["--extern", f"{crate}={metadata}"])
        return args
    return flags


def public_api(generator):
    def label(m):
        opts = re.sub(r"(order|priority|color|message): ", r".\1 = ", m[4].strip(" ,"))
        return f"Label.half_open({m[1]}, {m[2]}, {m[3]}, {opts}).unwrap()"

    def render(*args):
        rust, flurry = generator(*args)
        updated = re.sub(r"Label \{ file: (\w+), start: (\w+), end: (\w+), (.*?) \}", label, flurry)
        assert "Label {" not in updated
        return rust, updated
    return render


if __name__ == "__main__":
    parity.rust_flags = metadata_flags(parity.rust_flags)
    parity.render_case = public_api(parity.render_case)
    parity.multifile = public_api(parity.multifile)
    parity.main()
