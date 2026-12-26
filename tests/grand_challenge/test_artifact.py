"""Static inspection tests. No host toolchain or executable code is needed."""
import hashlib
from pathlib import Path
import struct
import tempfile
import unittest

if __package__:
    from .artifact import inspect_elf
else:
    from artifact import inspect_elf


def image(machine=62, kind=2):
    """One RX mapping with hot and cold text and 12 bytes of padding."""
    data = bytearray(512)
    struct.pack_into("<16sHHIQQQIHHHHHH", data, 0, b"\x7fELF\x02\x01\x01",
                     kind, machine, 1, 0x4000B0, 64, 256, 0, 64, 56, 2, 64, 4, 3)
    struct.pack_into("<IIQQQQQQ", data, 64, 1, 5, 176, 0x4000B0, 0, 24, 24, 16)
    struct.pack_into("<IIQQQQQQ", data, 120, 0x6474E551, 6, 0, 0, 0, 0, 4096, 16)
    data[176:184] = b"abcdefgh"
    data[192:196] = b"ijkl"
    names = b"\0.text\0.text.cold\0.shstrtab\0"
    data[200:200 + len(names)] = names
    struct.pack_into("<IIQQQQIIQQ", data, 320, 1, 1, 6, 0x4000B0, 176, 8, 0, 0, 16, 0)
    struct.pack_into("<IIQQQQIIQQ", data, 384, 7, 1, 6, 0x4000C0, 192, 4, 0, 0, 16, 0)
    struct.pack_into("<IIQQQQIIQQ", data, 448, 18, 3, 0, 0, 200, len(names), 0, 0, 1, 0)
    return data


class ArtifactTests(unittest.TestCase):
    def inspect(self, data, arch="x86_64"):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "linked"
            path.write_bytes(data)
            return inspect_elf(path, arch)

    def test_sections_and_segment_are_distinct(self):
        data = image()
        info = self.inspect(data)
        self.assertEqual(info, self.inspect(data))
        self.assertEqual(info["sha256"], hashlib.sha256(data).hexdigest())
        self.assertEqual(info["size_bytes"], 512)
        self.assertEqual(info["text_bytes"], 8)
        self.assertEqual(info["text_sha256"], hashlib.sha256(b"abcdefgh").hexdigest())
        self.assertEqual(info["cold_text_bytes"], 4)
        self.assertEqual(info["cold_text_sha256"], hashlib.sha256(b"ijkl").hexdigest())
        self.assertEqual(info["executable_file_bytes"], 24)
        self.assertEqual(info["program_headers"], 2)
        self.assertEqual(info["load_segments"][0]["permissions"], "r-x")
        self.assertEqual(info["gnu_stack"],
                         dict(permissions="rw-", requested_bytes=4096, alignment=16))

    def test_function_sizes_exclude_aliases_padding_and_overlaps(self):
        data = image()
        self.assertIsNone(self.inspect(data)["functions"])
        data.extend(bytes(256))
        struct.pack_into("<H", data, 60, 6)
        struct.pack_into("<IIQQQQIIQQ", data, 512, 0, 2, 0, 0, 640, 120, 5, 0, 8, 24)
        struct.pack_into("<IIQQQQIIQQ", data, 576, 0, 3, 0, 0, 760, 8, 0, 0, 1, 0)
        data[760:] = b"\0z\0a\0b\0\0"
        for i, (name, section, address, size) in enumerate([
            (1, 1, 0x4000B0, 6), (3, 1, 0x4000B0, 6),
            (5, 1, 0x4000B4, 3), (1, 2, 0x4000C0, 4),
        ], 1):
            struct.pack_into("<IBBHQQ", data, 640 + i * 24, name, 0x12, 0, section, address, size)
        funcs = self.inspect(data)["functions"]
        self.assertEqual((funcs["distinct_ranges"], funcs["covered_bytes"]), (3, 11))
        self.assertEqual([entry["size"] for entry in funcs["largest"]], [6, 4, 3])
        self.assertEqual(funcs["largest"][0], dict(symbol="a", section="text", offset=0, size=6))
        for offset, fmt, value in [(664, "I", 8), (680, "Q", 9), (568, "Q", 0), (552, "I", 6)]:
            bad = data.copy()
            struct.pack_into("<" + fmt, bad, offset, value)
            with self.subTest(offset=offset), self.assertRaises(ValueError):
                self.inspect(bad)

    def test_stack_request_zero_and_absent_differ(self):
        data = image()
        struct.pack_into("<Q", data, 160, 0)
        self.assertEqual(self.inspect(data)["gnu_stack"]["requested_bytes"], 0)
        struct.pack_into("<H", data, 56, 1)
        self.assertIsNone(self.inspect(data)["gnu_stack"])

    def test_machine_and_image_kind(self):
        info = self.inspect(image(183, 3), "aarch64")
        self.assertEqual((info["arch"], info["elf_type"]), ("aarch64", "ET_DYN"))
        for machine, arch in ((183, "x86_64"), (62, "aarch64"), (40, "arm")):
            with self.subTest(machine=machine, arch=arch), self.assertRaises(ValueError):
                self.inspect(image(machine), arch)

    def test_rejects_invalid_images(self):
        for offset, fmt, value in (
            (0, "B", 0),      # Magic
            (4, "B", 1),      # ELF32
            (5, "B", 2),      # Big-endian
            (16, "H", 1),     # Relocatable
            (24, "Q", 0),     # Shared object without an entry point
            (24, "Q", 1),     # Unmapped entry point
            (32, "Q", 511),   # Program table past EOF
            (40, "Q", 511),   # Section table past EOF
            (62, "H", 7),     # Section name table index
            (68, "I", 4),     # Entry point is no longer executable
            (104, "Q", 20),   # PT_LOAD memory smaller than file bytes
            (112, "Q", 3),    # Invalid alignment
            (320, "I", 18),   # No .text
            (344, "Q", 192),  # Inconsistent text file/virtual addresses
            (352, "Q", 32),   # .text extends past RX mapping
            (384, "I", 1),    # Duplicate .text
            (480, "Q", 400),  # Name table past EOF
        ):
            data = image()
            struct.pack_into("<" + fmt, data, offset, value)
            with self.subTest(offset=offset, value=value), self.assertRaises(ValueError):
                self.inspect(data)
        for length in (0, 10, 63, 511):
            with self.subTest(length=length), self.assertRaises(ValueError):
                self.inspect(image()[:length])


if __name__ == "__main__":
    unittest.main()
