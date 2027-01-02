from pathlib import Path
import sys
from PIL import Image

out = Path('../../static/media')
out.mkdir(exist_ok=True)
stage = '--stage' in sys.argv
name = 'md-stage' if stage else 'md-flight'
size = 80 if stage else 144
frames = []
for i in range(100):
    with Image.open(Path(sys.argv[1]) / f'{i}.png') as im:
        frames.append(im.convert('RGBA').resize((size, size), Image.Resampling.LANCZOS))
if not stage:
    frames[8].save(out / 'md-flight-still.png', optimize=True)
frames[0].save(out / f'{name}.webp', save_all=True, append_images=frames[1:],
               duration=[41, 42]*50, loop=0, method=5, quality=78)
with Image.open(out / f'{name}.webp') as im:
    assert im.n_frames == 100 and im.mode == 'RGBA'
    print(im.n_frames, im.size, (out / f'{name}.webp').stat().st_size)
