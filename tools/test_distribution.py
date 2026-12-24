"""Run from the exported tree as well as a developer checkout."""
import base64
import hashlib
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
BLITZ = ROOT / 'vendor/blitz-dom'


class Distribution(unittest.TestCase):
    def test_no_unattributed_marker_fonts(self):
        forbidden = {'0e0ac9d92203fe07d5dda97af40f1c38ce974e0c89d7f9718c92f73656d69aad',
                     '7329a2993846fd50bce1e3209f5c332628e1f00c31073c90d74b5e23ab5d875a'}
        for path in BLITZ.rglob('*'):
            if not path.is_file():
                continue
            data = path.read_bytes()
            with self.subTest(asset=path.name):
                self.assertNotIn(hashlib.sha256(data).hexdigest(), forbidden)
            for encoded in re.findall(rb'data:font/[^;]+;base64,([A-Za-z0-9+/=]+)', data):
                with self.subTest(inline=path.name):
                    self.assertNotIn(hashlib.sha256(base64.b64decode(encoded)).hexdigest(), forbidden)

    def test_list_marker_glyphs(self):
        text = (BLITZ / 'src/layout/list.rs').read_text(encoding='utf8')
        markers = ''.join(re.findall(r"Marker::Char\('(.)'\)", text))
        self.assertTrue(set('•◦▪▾▸□') <= set(markers))
        self.assertIn('Segoe UI Symbol', text)
        import sys
        if sys.platform != 'win32':
            self.skipTest('Windows font check')
        import ctypes as c
        gdi = c.windll.gdi32
        dc = gdi.CreateCompatibleDC(0)
        font = gdi.CreateFontW(-20, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 0, 0, 'Segoe UI Symbol')
        old = gdi.SelectObject(dc, font)
        try:
            family = c.create_unicode_buffer(64)
            gdi.GetTextFaceW(dc, len(family), family)
            self.assertEqual(family.value, 'Segoe UI Symbol')
            indices = (c.c_ushort * len(markers))()
            self.assertEqual(gdi.GetGlyphIndicesW(dc, markers, len(markers), indices, 1), len(markers))
            self.assertFalse(set(indices) & {0, 65535})
        finally:
            gdi.SelectObject(dc, old)
            gdi.DeleteObject(font)
            gdi.DeleteDC(dc)


if __name__ == '__main__':
    unittest.main()
