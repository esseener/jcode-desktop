"""Guard the canonical OiiO gold mark assets without a sibling checkout."""
from pathlib import Path
import base64
import io
import shutil
import struct
import subprocess
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
SVG = ROOT / "assets/icons/jcode.svg"
PNG = ROOT / "assets/app-icon/icon-1024.png"
PNG_256 = ROOT / "assets/app-icon/icon-256.png"
ICO = ROOT / "packaging/windows/jcode.ico"
NS = {"svg": "http://www.w3.org/2000/svg"}


def png_header(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise AssertionError("not a PNG")
    width, height = struct.unpack(">II", data[16:24])
    bit_depth, color_type = data[24], data[25]
    return width, height, bit_depth, color_type


class BrandAssetsTests(unittest.TestCase):
    def test_svg_embeds_the_transparent_gold_mark(self):
        root = ET.parse(SVG).getroot()
        self.assertEqual(root.attrib["viewBox"], "0 0 512 512")
        images = root.findall(".//svg:image", NS)
        self.assertEqual(len(images), 1)
        href = images[0].attrib.get("href") or images[0].attrib.get(
            "{http://www.w3.org/1999/xlink}href"
        )
        self.assertTrue(href.startswith("data:image/png;base64,"))
        embedded = base64.b64decode(href.split(",", 1)[1])
        width, height, bit_depth, color_type = png_header(embedded)
        self.assertEqual((width, height, bit_depth, color_type), (256, 256, 8, 6))

    def test_packaging_pngs_are_1024_and_256_rgba(self):
        for path, size in ((PNG, 1024), (PNG_256, 256)):
            data = path.read_bytes()
            width, height, bit_depth, color_type = png_header(data)
            self.assertEqual((width, height, bit_depth, color_type), (size, size, 8, 6))

    def test_windows_ico_carries_multi_size_transparent_frames(self):
        data = ICO.read_bytes()
        self.assertEqual(struct.unpack_from("<HHH", data, 0), (0, 1, 7))
        sizes = set()
        for index in range(7):
            entry = data[6 + index * 16 : 22 + index * 16]
            width = entry[0] or 256
            height = entry[1] or 256
            sizes.add((width, height))
        self.assertEqual(
            sizes,
            {(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)},
        )


if __name__ == "__main__":
    unittest.main()
