"""Generate the 1200 by 630 Sawyer social share image."""
from math import hypot
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

SCALE = 4
W, H = 1200, 630

BG = '#f7f5ee'
SURFACE = '#ffffff'
INK = '#161922'
INK_MUTED = '#42495a'
BORDER = '#1c2230'
BLUE = '#2f5dff'
BLUE_TEXT = '#1d43bd'
YELLOW = '#ffd84d'
MINT = '#c8f560'
MINT_BAR = '#32a852'
MINT_TINT = '#e3f7d2'
MINT_TEXT = '#1c5c2e'
CORAL = '#f05d68'

TERM_BG = '#141926'
TERM_BAR = '#1d2436'
TERM_LINE = '#2d364d'
TERM_INK = '#f4f2ea'
TERM_MUTED = '#aeb7cc'
TERM_TEAL = '#5eead4'
TERM_PATH = '#8cb4ff'
TERM_DEL_BG = '#321922'
TERM_DEL_FG = '#ffb3bc'
TERM_ADD_BG = '#162c22'
TERM_ADD_FG = '#a7f3c0'
TERM_MARK_BG = '#214734'
TERM_MARK_FG = '#d1fae5'
TERM_OK = '#86efac'

FONT_CANDIDATES = {
    'sans-heavy': [
        ('/System/Library/Fonts/Avenir Next.ttc', 8),
        ('/System/Library/Fonts/HelveticaNeue.ttc', 1),
        ('DejaVuSans-Bold.ttf', 0),
        ('/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf', 0),
    ],
    'sans-heavy-italic': [
        ('/System/Library/Fonts/Avenir Next.ttc', 9),
        ('/System/Library/Fonts/HelveticaNeue.ttc', 3),
        ('DejaVuSans-BoldOblique.ttf', 0),
        ('/usr/share/fonts/truetype/dejavu/DejaVuSans-BoldOblique.ttf', 0),
    ],
    'sans-bold': [
        ('/System/Library/Fonts/HelveticaNeue.ttc', 1),
        ('/System/Library/Fonts/Avenir Next.ttc', 0),
        ('DejaVuSans-Bold.ttf', 0),
        ('/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf', 0),
    ],
    'sans': [
        ('/System/Library/Fonts/HelveticaNeue.ttc', 10),
        ('/System/Library/Fonts/HelveticaNeue.ttc', 0),
        ('DejaVuSans.ttf', 0),
        ('/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf', 0),
    ],
    'mono-bold': [
        ('/System/Library/Fonts/Menlo.ttc', 1),
        ('DejaVuSansMono-Bold.ttf', 0),
        ('/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf', 0),
    ],
    'mono': [
        ('/System/Library/Fonts/Menlo.ttc', 0),
        ('DejaVuSansMono.ttf', 0),
        ('/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf', 0),
    ],
}


def load_font(role, size):
    """Return the first available TrueType font for the given role."""
    px = round(size * SCALE)
    for path, index in FONT_CANDIDATES[role]:
        try:
            return ImageFont.truetype(path, px, index=index)
        except OSError:
            continue
    raise RuntimeError(f'No usable font found for role {role!r}')


def quad(p0, p1, p2, steps=16):
    """Sample a quadratic Bezier curve into line vertices."""
    pts = []
    for i in range(steps + 1):
        t = i / steps
        u = 1.0 - t
        x = u * u * p0[0] + 2 * u * t * p1[0] + t * t * p2[0]
        y = u * u * p0[1] + 2 * u * t * p1[1] + t * t * p2[1]
        pts.append((x, y))
    return pts


def body_polygon():
    """Return vertices matching the saw-cut terminal path in mark.svg."""
    return (
        quad((12, 40), (12, 18), (34, 18))
        + quad((190, 18), (212, 18), (212, 40))
        + [
            (212, 98),
            (174, 100),
            (178, 134),
            (140, 136),
            (144, 170),
            (106, 172),
            (110, 206),
        ]
        + quad((34, 206), (12, 206), (12, 184))
    )


def titlebar_polygon():
    """Return vertices matching the yellow titlebar path in mark.svg."""
    return (
        [(12, 64)]
        + quad((12, 40), (12, 18), (34, 18))
        + quad((190, 18), (212, 18), (212, 40))
        + [(212, 64)]
    )


def stroke_closed_round(draw, pts, width, color):
    """Draw a closed polyline with exact round joins."""
    r = width / 2.0
    n = len(pts)
    for i in range(n):
        x0, y0 = pts[i]
        x1, y1 = pts[(i + 1) % n]
        dx, dy = x1 - x0, y1 - y0
        length = hypot(dx, dy)
        if length > 1e-6:
            nx, ny = -dy / length * r, dx / length * r
            draw.polygon(
                [(x0 + nx, y0 + ny), (x1 + nx, y1 + ny), (x1 - nx, y1 - ny), (x0 - nx, y0 - ny)],
                fill=color,
            )
        draw.ellipse((x0 - r, y0 - r, x0 + r, y0 + r), fill=color)


def stroke_chevron_miter(draw, p0, p1, p2, width, color):
    """Draw a two-segment chevron with butt caps and a miter join."""
    half = width / 2.0

    def seg_normals(a, b):
        dx, dy = b[0] - a[0], b[1] - a[1]
        length = hypot(dx, dy)
        return (-dy / length, dx / length)

    def intersect(a1, a2, b1, b2):
        d1x, d1y = a2[0] - a1[0], a2[1] - a1[1]
        d2x, d2y = b2[0] - b1[0], b2[1] - b1[1]
        det = d1x * d2y - d1y * d2x
        t = ((b1[0] - a1[0]) * d2y - (b1[1] - a1[1]) * d2x) / det
        return (a1[0] + t * d1x, a1[1] + t * d1y)

    n1 = seg_normals(p0, p1)
    n2 = seg_normals(p1, p2)
    outer0 = (p0[0] + n1[0] * half, p0[1] + n1[1] * half)
    inner0 = (p0[0] - n1[0] * half, p0[1] - n1[1] * half)
    outer1a = (p1[0] + n1[0] * half, p1[1] + n1[1] * half)
    inner1a = (p1[0] - n1[0] * half, p1[1] - n1[1] * half)
    outer1b = (p1[0] + n2[0] * half, p1[1] + n2[1] * half)
    inner1b = (p1[0] - n2[0] * half, p1[1] - n2[1] * half)
    outer2 = (p2[0] + n2[0] * half, p2[1] + n2[1] * half)
    inner2 = (p2[0] - n2[0] * half, p2[1] - n2[1] * half)

    outer_join = intersect(outer0, outer1a, outer1b, outer2)
    inner_join = intersect(inner0, inner1a, inner1b, inner2)
    draw.polygon([outer0, outer_join, outer2, inner2, inner_join, inner0], fill=color)


def draw_mark(draw, x, y, size):
    """Render public/mark.svg at (x, y) in logical pixels."""
    unit = (size * SCALE) / 240.0
    ox, oy = x * SCALE, y * SCALE

    def map_pts(pts, dx=0.0, dy=0.0):
        return [(ox + (px + dx) * unit, oy + (py + dy) * unit) for px, py in pts]

    body = body_polygon()
    shadow = map_pts(body, 10, 10)
    draw.polygon(shadow, fill=BLUE)
    stroke_closed_round(draw, shadow, 12 * unit, BLUE)

    fg_body = map_pts(body)
    draw.polygon(fg_body, fill=INK)
    draw.polygon(map_pts(titlebar_polygon()), fill=YELLOW)
    stroke_closed_round(draw, fg_body, 12 * unit, INK)

    for cx, cy, color in [(44, 41, CORAL), (71, 41, BLUE), (98, 41, INK)]:
        px, py, r = ox + cx * unit, oy + cy * unit, 9 * unit
        draw.ellipse((px - r, py - r, px + r, py + r), fill=color)

    p0 = (ox + 42 * unit, oy + 90 * unit)
    p1 = (ox + 72 * unit, oy + 117 * unit)
    p2 = (ox + 42 * unit, oy + 144 * unit)
    stroke_chevron_miter(draw, p0, p1, p2, 20 * unit, MINT)

    draw.rectangle(
        (ox + 86 * unit, oy + 136 * unit, ox + 122 * unit, oy + 156 * unit),
        fill=BG,
    )


def rect(draw, box, fill=None, outline=None, width=0):
    """Draw a rectangle using logical pixel coordinates."""
    scaled = tuple(round(v * SCALE) for v in box)
    draw.rectangle(scaled, fill=fill, outline=outline, width=round(width * SCALE))


def text(draw, x, y, value, font, fill=INK, anchor='lt'):
    """Draw text at logical pixel coordinates."""
    draw.text((round(x * SCALE), round(y * SCALE)), value, fill=fill, font=font, anchor=anchor)


def text_width(draw, value, font):
    """Measure logical pixel width of a text string."""
    left, _, right, _ = draw.textbbox((0, 0), value, font=font)
    return (right - left) / SCALE


def build():
    """Render and write website/public/sawyer.png."""
    image = Image.new('RGB', (W * SCALE, H * SCALE), BG)
    draw = ImageDraw.Draw(image)

    # Top four-color neo-brutalist stripe matching the homepage spec strip.
    stripe_colors = [MINT_BAR, BLUE, YELLOW, CORAL]
    seg = W / len(stripe_colors)
    for idx, color in enumerate(stripe_colors):
        rect(draw, (idx * seg, 0, (idx + 1) * seg, 9), fill=color)

    # Header bar: Sawyer mark, wordmark, badge, and domain.
    draw_mark(draw, 64, 38, 66)
    header_cy = 71

    f_brand = load_font('mono-bold', 36)
    f_badge = load_font('mono-bold', 15)
    f_domain = load_font('mono-bold', 24)
    f_h1 = load_font('sans-heavy', 55)
    f_h1_italic = load_font('sans-heavy-italic', 55)
    f_lead = load_font('sans', 23)
    f_bar = load_font('mono-bold', 15)
    f_term = load_font('mono', 20)
    f_term_bold = load_font('mono-bold', 20)

    text(draw, 144, header_cy, 'SAWYER', f_brand, INK, anchor='lm')

    badge_text = 'OPEN-SOURCE · RUST + QUINT'
    bw = text_width(draw, badge_text, f_badge) + 24
    bx, bh = 304, 32
    by = header_cy - bh / 2
    rect(draw, (bx, by, bx + bw, by + bh), fill=MINT_TINT, outline=MINT_BAR, width=1.5)
    text(draw, bx + 12, header_cy, badge_text, f_badge, MINT_TEXT, anchor='lm')

    text(draw, 1136, header_cy, 'sawyer.build', f_domain, BLUE_TEXT, anchor='rm')
    rect(draw, (64, 120, 1136, 122), fill=BORDER)

    # Headline and concise summary matching the homepage hero.
    text(draw, 64, 146, 'A small, formally verified', f_h1, INK)
    async_word = 'async'
    baseline_y = 254
    text(draw, 64, baseline_y, async_word, f_h1_italic, BLUE_TEXT, anchor='ls')
    harness_x = 64 + draw.textlength(async_word, font=f_h1_italic) / SCALE + 4
    text(draw, harness_x, baseline_y, ' harness.', f_h1, BLUE_TEXT, anchor='ls')
    text(
        draw,
        64,
        286,
        'Written in Rust, specified in Quint, and benchmarked for low memory.',
        f_lead,
        INK_MUTED,
    )

    # Terminal showcase frame with hard blue offset shadow.
    tx0, ty0, tx1, ty1 = 64, 336, 1128, 578
    bar_h = 40
    rect(draw, (tx0 + 8, ty0 + 8, tx1 + 8, ty1 + 8), fill=BLUE)
    rect(draw, (tx0, ty0, tx1, ty1), fill=TERM_BG, outline=BORDER, width=2)
    rect(draw, (tx0 + 2, ty0 + 2, tx1 - 2, ty0 + bar_h), fill=TERM_BAR)
    rect(draw, (tx0 + 2, ty0 + bar_h, tx1 - 2, ty0 + bar_h + 1.5), fill=TERM_LINE)

    bar_cy = ty0 + bar_h / 2
    bx_cur = tx0 + 20
    for seg_text, seg_color, gap in [
        ('SAWYER -I', MINT, 24),
        ('crates/billing/src/retry.rs', TERM_PATH, 16),
        ('+1', TERM_OK, 10),
        ('-1', '#fda4af', 0),
    ]:
        text(draw, bx_cur, bar_cy, seg_text, f_bar, seg_color, anchor='lm')
        bx_cur += text_width(draw, seg_text, f_bar) + gap
    text(draw, tx1 - 20, bar_cy, '<10 MB launch  ·  ~/billing', f_bar, TERM_MUTED, anchor='rm')

    # Terminal body lines.
    row_x = tx0 + 24
    y = ty0 + bar_h + 33

    # Tool edit header.
    text(draw, row_x, y, '•', f_term_bold, TERM_TEAL, anchor='lm')
    text(draw, row_x + 22, y, 'edit', f_term_bold, TERM_TEAL, anchor='lm')
    text(
        draw,
        row_x + 86,
        y,
        'Cap retry backoff to prevent shift overflow.',
        f_term,
        '#d6dbea',
        anchor='lm',
    )

    # Diff block with left accent rail.
    diff_y = y + 25
    diff_x0, diff_x1 = row_x + 14, tx1 - 24
    rect(draw, (diff_x0 - 10, diff_y, diff_x0 - 7, diff_y + 74), fill='#495675')

    # Deleted line.
    rect(draw, (diff_x0, diff_y, diff_x1, diff_y + 34), fill=TERM_DEL_BG)
    text(draw, diff_x0 + 12, diff_y + 17, '-', f_term_bold, TERM_DEL_FG, anchor='lm')
    text(
        draw,
        diff_x0 + 36,
        diff_y + 17,
        'let delay = base_ms * (1 << attempt);',
        f_term,
        TERM_DEL_FG,
        anchor='lm',
    )

    # Added line with highlighted fix span.
    add_y = diff_y + 38
    rect(draw, (diff_x0, add_y, diff_x1, add_y + 36), fill=TERM_ADD_BG)
    text(draw, diff_x0 + 12, add_y + 18, '+', f_term_bold, TERM_ADD_FG, anchor='lm')
    prefix = 'let delay = base_ms.'
    hl = 'saturating_mul(1 << attempt.min(6))'
    suffix = ';'
    px = diff_x0 + 36
    text(draw, px, add_y + 18, prefix, f_term, TERM_ADD_FG, anchor='lm')
    hl_x = px + text_width(draw, prefix, f_term)
    hl_w = text_width(draw, hl, f_term)
    rect(draw, (hl_x - 3, add_y + 4, hl_x + hl_w + 3, add_y + 32), fill=TERM_MARK_BG)
    text(draw, hl_x, add_y + 18, hl, f_term, TERM_MARK_FG, anchor='lm')
    text(draw, hl_x + hl_w + 2, add_y + 18, suffix, f_term, TERM_ADD_FG, anchor='lm')

    # Verification footer line inside terminal.
    test_y = add_y + 52
    text(draw, row_x, test_y, '$', f_term_bold, YELLOW)
    text(draw, row_x + 22, test_y, 'bash', f_term_bold, TERM_TEAL)
    text(draw, row_x + 86, test_y, 'cargo test', f_term, '#d6dbea')
    text(
        draw,
        tx1 - 24,
        test_y,
        '14 passed  ·  0 Quint violations',
        f_term_bold,
        TERM_OK,
        anchor='rt',
    )

    out = image.resize((W, H), Image.Resampling.LANCZOS)
    target = Path(__file__).resolve().parents[1] / 'public' / 'sawyer.png'
    out.save(target, optimize=True)


if __name__ == '__main__':
    build()
