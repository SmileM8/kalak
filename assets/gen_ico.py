"""Write assets/kalak.ico (BMP for small sizes, PNG for 256) from the logo."""
import struct, zlib, importlib.util, pathlib

spec = importlib.util.spec_from_file_location("genlogo", pathlib.Path(__file__).with_name("gen_logo_base.py"))
logo = importlib.util.module_from_spec(spec); spec.loader.exec_module(logo)

SIZES = [16, 24, 32, 48, 64, 128, 256]
blobs = []

for size in SIZES:
    rgba = logo.render(size, supersample=4 if size <= 128 else 2)
    if size >= 256:
        blobs.append((size, 'png', logo.png_bytes(size, size, rgba)))
    else:
        # BITMAPINFOHEADER + BGRA bottom-up + empty AND mask
        hdr = struct.pack('<IiiHHIIiiII', 40, size, size * 2, 1, 32, 0, size * size * 4, 0, 0, 0, 0)
        rows = bytearray()
        for y in range(size - 1, -1, -1):
            for x in range(size):
                o = (y * size + x) * 4
                r, g, b, a = rgba[o], rgba[o+1], rgba[o+2], rgba[o+3]
                rows += bytes((b, g, r, a))
        mask_row = ((size + 31) // 32) * 4
        mask = bytes(mask_row * size)
        blobs.append((size, 'bmp', hdr + bytes(rows) + mask))

count = len(blobs)
icondir = struct.pack('<HHH', 0, 1, count)
offset = 6 + 16 * count
entries, data = b'', b''
for size, kind, blob in blobs:
    entries += struct.pack('<BBBBHHII', 0 if size >= 256 else size, 0 if size >= 256 else size,
                           0, 0, 1, 32, len(blob), offset)
    data += blob
    offset += len(blob)

pathlib.Path('assets/kalak.ico').write_bytes(icondir + entries + data)
print("wrote assets/kalak.ico", count, "images,", 6 + 16*count + len(data), "bytes")
