"""Pure-stdlib rasteriser shared by the PNG and ICO generators."""
import struct, zlib

BG_TOP, BG_BOT = (24, 24, 31), (13, 13, 17)
A1, A2 = (255, 92, 69), (255, 163, 72)
PAGE = (240, 241, 246)
K = [((0.33, 0.24), (0.33, 0.76)), ((0.33, 0.52), (0.68, 0.24)), ((0.33, 0.52), (0.68, 0.76))]
STROKE = 0.088

def lerp(a, b, t):
    return tuple(int(round(a[i] + (b[i] - a[i]) * t)) for i in range(3))

def inside_round_rect(x, y, x0, y0, x1, y1, r):
    if x < x0 or x > x1 or y < y0 or y > y1:
        return False
    cx, cy = min(max(x, x0 + r), x1 - r), min(max(y, y0 + r), y1 - r)
    dx, dy = x - cx, y - cy
    return dx * dx + dy * dy <= r * r

def seg_dist(px, py, ax, ay, bx, by):
    vx, vy = bx - ax, by - ay
    wx, wy = px - ax, py - ay
    L = vx * vx + vy * vy
    t = 0.0 if L == 0 else max(0.0, min(1.0, (wx * vx + wy * vy) / L))
    dx, dy = px - (ax + t * vx), py - (ay + t * vy)
    return (dx * dx + dy * dy) ** 0.5

def render(size, supersample=4):
    W = size * supersample
    acc = bytearray(size * size * 4)
    for yi in range(size):
        for xi in range(size):
            rs = gs = bs = asum = 0
            for dy in range(supersample):
                for dx in range(supersample):
                    x = (xi * supersample + dx + 0.5) / W
                    y = (yi * supersample + dy + 0.5) / W
                    r = g = b = a = 0
                    if inside_round_rect(x, y, 0.02, 0.02, 0.98, 0.98, 0.20):
                        col = lerp(BG_TOP, BG_BOT, y)
                        d = ((x - 0.92) ** 2 + (y - 0.95) ** 2) ** 0.5
                        col = lerp(col, A1, max(0.0, 1.0 - d / 0.65) ** 2 * 0.55)
                        r, g, b, a = col[0], col[1], col[2], 255
                        if inside_round_rect(x, y, 0.20, 0.17, 0.62, 0.83, 0.045):
                            r, g, b = PAGE
                        kcol = lerp(A1, A2, (x + y) / 2)
                        if any(seg_dist(x, y, *k[0], *k[1]) <= STROKE for k in K):
                            r, g, b = kcol
                        elif inside_round_rect(x, y, 0.20, 0.17, 0.246, 0.83, 0.0):
                            r, g, b = (206, 208, 218)
                    rs += r * a; gs += g * a; bs += b * a; asum += a
            o = (yi * size + xi) * 4
            if asum:
                acc[o] = min(255, rs // asum); acc[o+1] = min(255, gs // asum)
                acc[o+2] = min(255, bs // asum); acc[o+3] = asum // (supersample * supersample)
    return acc

def png_bytes(w, h, rgba):
    raw = b''.join(b'\x00' + bytes(rgba[y*w*4:(y+1)*w*4]) for y in range(h))
    def chunk(tag, payload):
        return struct.pack('>I', len(payload)) + tag + payload + struct.pack('>I', zlib.crc32(tag + payload) & 0xffffffff)
    return (b'\x89PNG\r\n\x1a\n'
            + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(raw, 9)) + chunk(b'IEND', b''))
