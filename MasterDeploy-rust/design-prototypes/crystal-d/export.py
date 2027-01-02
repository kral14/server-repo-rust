from pathlib import Path
import sys
from PIL import Image

out = Path('../../static/media')
out.mkdir(exist_ok=True)
frames = []
for i in range(100):
    with Image.open(Path(sys.argv[1]) / f'{i}.png') as im:
        frames.append(im.convert('RGBA').resize((144, 144), Image.Resampling.LANCZOS))
frames[8].save(out / 'md-flight-still.png', optimize=True)
frames[0].save(out / 'md-flight.webp', save_all=True, append_images=frames[1:],
               duration=[41, 42]*50, loop=0, method=5, quality=78)
with Image.open(out / 'md-flight.webp') as im:
    assert im.n_frames == 100 and im.mode == 'RGBA'
    print(im.n_frames, im.size, (out / 'md-flight.webp').stat().st_size)
