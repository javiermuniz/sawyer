"""Generate the 1200 by 630 share image with Pillow and DejaVu fonts."""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

image = Image.new('RGB', (1200, 630), '#f8f7ef')
draw = ImageDraw.Draw(image)
ink = '#18231e'
accent = '#ff6332'


def label(x, y, text, size, color=ink, face='Sans'):
    font = ImageFont.truetype(f'DejaVu{face}.ttf', size)
    draw.text((x, y), text, fill=color, font=font, anchor='lt')


draw.rounded_rectangle((76, 70, 146, 140), 14, fill=accent)
draw.line([(91, 90), (105, 105), (91, 120)], fill=ink, width=7)
draw.line([(110, 120), (132, 120)], fill=ink, width=7)
draw.line([(113, 90), (132, 90)], fill=ink, width=7)
label(166, 85, 'Sawyer', 47, face='Sans-Bold')
label(890, 98, 'sawyer.build', 29, face='SansMono')
label(76, 193, 'An open-source coding agent', 60, face='Sans-Bold')
label(76, 274, 'for your terminal.', 60, '#b3340e', 'Sans-Bold')
draw.rounded_rectangle((76, 374, 1124, 562), 22, fill=ink)
for i, (color, line) in enumerate([
    ('#f8f7ef', '$ sawyer --no-tools -p @total.js "Fix the empty cart."'),
    ('#ffa187', '-  items.reduce((a, b) => a + b)'),
    ('#adeda0', '+  items.reduce((a, b) => a + b, 0)'),
]):
    label(114, 409 + i * 48, line, 26, color, 'SansMono')
image.save(Path(__file__).resolve().parents[1] / 'public' / 'sawyer.png', optimize=True)
