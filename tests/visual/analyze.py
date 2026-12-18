"""What record.py recorded: contact sheets, a video and findings for each operation. See README.md."""
import bisect
import json
import os
import re
import struct
import subprocess

from PIL import Image, ImageChops, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
HEADER = struct.Struct("<QIII")
# Flashes are looked for in squares this large, of which this share of the pixels must show the background.
FLASH_TILE, FLASH_SHARE = 8, 0.25
# Flicker and stretched edges in squares this large.
FLICKER_TILE = STREAK_TILE = 16
# Regions of fewer squares than this are not worth a line: a text cursor, a few letters.
SMALLEST_REGION = 4
# Frames of one sheet file, and across.
PER_SHEET, COLUMNS, THUMB = 24, 4, 480
# Times when nothing changed are shortened to this much in the video, seconds.
LONGEST_PAUSE = 0.5
FPS = 60
RED, ORANGE, MAGENTA, WHITE, GREY = (255, 40, 40), (255, 170, 0), (255, 0, 255), (255, 255, 255), (150, 150, 150)
# What is looked for, worst first, and the color of the frame around it on a sheet.
KINDS = {"flash": RED, "stretched": MAGENTA, "flicker": ORANGE}


def background_colors():
    """What a flash shows: ri3's background, and black."""
    with open(f"{HERE}/../../crates/ri3/src/backend/mod.rs") as file:
        values = re.search(r"CLEAR_COLOR: \[f32; 4\] = \[([^\]]*)\]", file.read()).group(1).split(",")
    return {(0, 0, 0), tuple(round(float(v) * 255) for v in values[:3])}


class Recording:
    """The frames of one `OUTPUT.rec`."""

    def __init__(self, path):
        self.file = open(path, "rb")
        self.times, self.frames = [], []
        length = os.path.getsize(path)
        at = 0
        while at + HEADER.size <= length:
            self.file.seek(at)
            time, width, height, stride = HEADER.unpack(self.file.read(HEADER.size))
            end = at + HEADER.size + stride * height
            if end > length:
                break  # ri3 was ended while it wrote.
            self.times.append(time)
            self.frames.append((at + HEADER.size, width, height, stride))
            at = end
        self.cache = {}

    def image(self, i):
        if i not in self.cache:
            at, width, height, stride = self.frames[i]
            self.file.seek(at)
            data = self.file.read(stride * height)
            if len(self.cache) > 8:
                del self.cache[next(iter(self.cache))]
            self.cache[i] = Image.frombytes("RGB", (width, height), data, "raw", "BGRX", stride)
        return self.cache[i]


def brightest(image):
    """The largest of the three channels of each pixel."""
    red, green, blue = image.split()
    return ImageChops.lighter(ImageChops.lighter(red, green), blue)


def mask_of(image, color):
    """255 where the image shows `color`, else 0."""
    difference = ImageChops.difference(image, Image.new("RGB", image.size, color))
    return brightest(difference).point(lambda v: 0 if v else 255)


def tiles(mask, size, share):
    """The squares of `size` pixels of which at least `share` is set in `mask`, as (column, row)."""
    small = mask.reduce(size)
    threshold = max(1, int(255 * share))
    width = small.width
    return {(i % width, i // width) for i, v in enumerate(small.tobytes()) if v >= threshold}


def regions(squares, size, limit):
    """Groups touching squares into rectangles [x, y, width, height] in pixels, the largest first."""
    squares, found = set(squares), []
    while squares:
        group = [squares.pop()]
        for x, y in group:
            for near in ((x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1), (x - 1, y - 1), (x + 1, y + 1),
                         (x - 1, y + 1), (x + 1, y - 1)):
                if near in squares:
                    squares.remove(near)
                    group.append(near)
        if len(group) >= SMALLEST_REGION:
            xs, ys = [x for x, _ in group], [y for _, y in group]
            left, top = min(xs) * size, min(ys) * size
            right = min(limit[0], (max(xs) + 1) * size)
            bottom = min(limit[1], (max(ys) + 1) * size)
            found.append((len(group), [left, top, right - left, bottom - top]))
    return [box for _, box in sorted(found, reverse=True)]


def flashes(recording, before, frames):
    """For each frame between the first and the last picture, where it shows the background and neither of those does."""
    found = {}
    if len(frames) < 2:
        return found
    ends = [recording.image(before), recording.image(frames[-1])]
    allowed = {color: [ImageChops.invert(mask_of(end, color)) for end in ends] for color in background_colors()}
    for i in frames[:-1]:
        squares = set()
        for color, (not_before, not_after) in allowed.items():
            mask = ImageChops.darker(mask_of(recording.image(i), color), ImageChops.darker(not_before, not_after))
            squares |= tiles(mask, FLASH_TILE, FLASH_SHARE)
        boxes = regions(squares, FLASH_TILE, recording.image(i).size)
        if boxes:
            found[i] = boxes
    return found


def differs_from_moved(image, x, y, by):
    """255 where a pixel differs from the one `x` to the left and `y` above by more than `by`, else 0."""
    difference = ImageChops.difference(image, ImageChops.offset(image, x, y))
    return brightest(difference).point(lambda v: 255 if v > by else 0)


def streaks(image):
    """Squares of stripes: every line of pixels (nearly) like the one before it, but not of one color. That is what a
    single row or column of a window looks like when it is stretched over the place the window has not drawn yet."""
    found = set()
    for along, across in (((0, 1), (1, 0)), ((1, 0), (0, 1))):
        # Stretching blurs a little, so the lines are not quite alike; the stripes themselves have clear edges.
        same = ImageChops.invert(differs_from_moved(image, *along, 4))
        found |= tiles(same, STREAK_TILE, 0.98) & tiles(differs_from_moved(image, *across, 16), STREAK_TILE, 0.1)
    # Only where there are three by three: borders and titlebars are stripes too, but thinner.
    blocks = [{(x + dx, y + dy) for dx in range(3) for dy in range(3)} for x, y in found]
    return set().union(*(block for block in blocks if block <= found))


def stretched(recording, before, frames):
    """For each frame between the first and the last picture, where it has stripes and neither of those does."""
    found = {}
    if len(frames) < 2:
        return found
    usual = streaks(recording.image(before)) | streaks(recording.image(frames[-1]))
    for i in frames[:-1]:
        boxes = regions(streaks(recording.image(i)) - usual, STREAK_TILE, recording.image(i).size)
        if boxes:
            found[i] = boxes
    return found


def flickers(recording, before, frames):
    """Where the picture changes and then shows what it did earlier in the same operation, by the frame that goes back."""
    found, history, previous = {}, {}, before
    for i in frames:
        earlier, image = recording.image(previous), recording.image(i)
        changed = brightest(ImageChops.difference(earlier, image)).point(lambda v: 255 if v else 0)
        back = set()
        for square in tiles(changed, FLICKER_TILE, 0):
            x, y = square[0] * FLICKER_TILE, square[1] * FLICKER_TILE
            box = (x, y, x + FLICKER_TILE, y + FLICKER_TILE)
            seen = history.setdefault(square, [hash(earlier.crop(box).tobytes())])
            now = hash(image.crop(box).tobytes())
            if now in seen[:-1]:
                back.add(square)
            if now != seen[-1]:
                seen.append(now)
        boxes = regions(back, FLICKER_TILE, image.size)
        if boxes:
            found[i] = boxes
        previous = i
    return found


def operations(recording, marks):
    """Each operation with its frames and findings."""
    found = []
    for mark, following in zip(marks, marks[1:]):
        if not mark["operation"]:
            continue
        start = bisect.bisect_right(recording.times, mark["sent"])
        end = bisect.bisect_right(recording.times, following["sent"])
        if start == 0:
            continue
        before, frames = start - 1, list(range(start, end))
        picture = lambda i: recording.image(i).tobytes()
        first_picture, last_picture = picture(before), picture(frames[-1] if frames else before)
        found.append({
            "operation": mark["operation"], "commands": mark["commands"], "before": before, "frames": frames,
            "ms": [(recording.times[i] - mark["sent"]) / 1e6 for i in frames],
            "intermediate": [i for i in frames[:-1] if picture(i) not in (first_picture, last_picture)],
            "flash": flashes(recording, before, frames),
            "stretched": stretched(recording, before, frames),
            "flicker": flickers(recording, before, frames),
        })
    return found


def font(size):
    return ImageFont.truetype("DejaVuSans.ttf", size)


def thumbnail(recording, operation, n, width):
    """Frame `n` of an operation (-1 is the picture before), labelled, its findings framed."""
    i = operation["before"] if n < 0 else operation["frames"][n]
    image = recording.image(i)
    height = round(image.height * width / image.width)
    result = Image.new("RGB", (width, height + 22), (60, 0, 60))
    result.paste(image.resize((width, height), Image.Resampling.BOX), (0, 22))
    draw = ImageDraw.Draw(result)
    scale = width / image.width
    for kind, color in reversed(KINDS.items()):
        for x, y, w, h in operation[kind].get(i, []):
            draw.rectangle((x * scale, 22 + y * scale, (x + w) * scale - 1, 22 + (y + h) * scale - 1), outline=color, width=2)
    label = "start" if n < 0 else f"+{operation['ms'][n]:.1f} ms  #{n + 1}"
    notes = [kind for kind in KINDS if i in operation[kind]]
    if n >= 0 and i in operation["intermediate"]:
        notes.insert(0, "between")
    draw.text((4, 2), "  ".join([label, *notes]), font=font(15), fill=next((color for kind, color in KINDS.items() if kind in notes), WHITE))
    return result


def sheets(path, title, recordings, operation_by_build):
    """One operation's frames in PNG files. With two builds they are side by side, frame by frame."""
    builds = list(operation_by_build)
    columns = COLUMNS if len(builds) == 1 else len(builds)
    width = THUMB if len(builds) == 1 else THUMB * 2
    total = max(len(o["frames"]) for o in operation_by_build.values())
    per_page = PER_SHEET if len(builds) == 1 else PER_SHEET // 2
    cells = []
    for n in range(-1, total):
        for build in builds:
            operation = operation_by_build[build]
            fits = n < len(operation["frames"])
            cells.append(thumbnail(recordings[build], operation, n, width) if fits else None)
    pages = [cells[at:at + per_page] for at in range(0, len(cells), per_page)]
    written = []
    for number, page in enumerate(pages):
        cell_width, cell_height = cells[0].size
        rows = (len(page) + columns - 1) // columns
        head = 26 if len(builds) == 1 else 50
        sheet = Image.new("RGB", (columns * (cell_width + 4), head + rows * (cell_height + 4)), (20, 20, 20))
        draw = ImageDraw.Draw(sheet)
        draw.text((6, 4), title + (f"  (page {number + 1} of {len(pages)})" if len(pages) > 1 else ""), font=font(16), fill=WHITE)
        if len(builds) > 1:
            for column, build in enumerate(builds):
                draw.text((6 + column * (cell_width + 4), 28), build, font=font(16), fill=GREY)
        for at, cell in enumerate(page):
            if cell:
                sheet.paste(cell, ((at % columns) * (cell_width + 4), head + (at // columns) * (cell_height + 4)))
        written.append(f"{path}{f'-{number + 1}' if len(pages) > 1 else ''}.png")
        sheet.save(written[-1], compress_level=1)
    return written


def write_video(path, recording, marks):
    """The whole recording as an mp4: at the speed it happened, long pauses shortened, the operation written below."""
    if not recording.frames:
        return
    width, height = recording.image(0).size
    command = ["ffmpeg", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "bgr0", "-s", f"{width}x{height + 24}",
               "-r", str(FPS), "-i", "-", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
               path]
    encoder = subprocess.Popen(command, stdin=subprocess.PIPE)
    sent = [mark["sent"] for mark in marks]
    owed = 0.0
    for i, time in enumerate(recording.times):
        pause = (recording.times[i + 1] - time) / 1e9 if i + 1 < len(recording.times) else LONGEST_PAUSE
        owed += min(pause, LONGEST_PAUSE) * FPS
        # Every frame is in the video, even two that came faster than it plays.
        count = max(1, round(owed))
        owed -= count
        picture = Image.new("RGB", (width, height + 24))
        picture.paste(recording.image(i), (0, 0))
        at = bisect.bisect_left(sent, time) - 1
        if at >= 0 and marks[at]["operation"]:
            text = f"{marks[at]['operation']}: {'; '.join(marks[at]['commands'])}    +{(time - sent[at]) / 1e6:.1f} ms"
        else:
            text = "(setting up and warming up)"
        ImageDraw.Draw(picture).text((8, height + 3), text, font=font(16), fill=WHITE)
        data = picture.tobytes("raw", "BGRX")
        for _ in range(count):
            encoder.stdin.write(data)
    encoder.stdin.close()
    if encoder.wait():
        raise RuntimeError("ffmpeg failed")


def scenario(out, name, description, directories, video, full_size):
    """Sheets, videos and findings of one scenario, recorded in one directory per build."""
    recordings, found = {}, {}
    os.makedirs(f"{out}/sheets/{name}", exist_ok=True)
    for build, directory in directories.items():
        recordings[build] = Recording(f"{directory}/HEADLESS-1.rec")
        with open(f"{directory}/marks.json") as file:
            marks = json.load(file)
        found[build] = operations(recordings[build], marks)
        if video:
            write_video(f"{out}/{name}{'-before' if build == 'before' else ''}.mp4", recordings[build], marks)
    builds = sorted(found, key=lambda build: build != "before")
    results = []
    for number, operation in enumerate(found["now"]):
        by_build = {build: found[build][number] for build in builds}
        title = f"{name}  {number + 1:02}  {operation['operation']}: {'; '.join(operation['commands'])}"
        slug = f"{out}/sheets/{name}/{number + 1:02}-{operation['operation'].replace(' ', '-')}"
        files = sheets(slug, title, recordings, by_build)
        if full_size:
            for build in builds:
                frames = f"{out}/frames/{name}/{number + 1:02}-{build}"
                os.makedirs(frames, exist_ok=True)
                for n, i in enumerate([by_build[build]["before"], *by_build[build]["frames"]]):
                    recordings[build].image(i).save(f"{frames}/{n:02}.png", compress_level=1)
        result = {"number": number + 1, "operation": operation["operation"], "commands": operation["commands"],
                  "sheets": [os.path.relpath(f, out) for f in files], "builds": {}}
        for build in builds:
            o = by_build[build]
            number_of = {i: n + 1 for n, i in enumerate(o["frames"])}
            result["builds"][build] = {
                "frames": len(o["frames"]),
                "first_change_ms": round(o["ms"][0], 1) if o["ms"] else None,
                "final_ms": round(o["ms"][-1], 1) if o["ms"] else None,
                "intermediate": [number_of[i] for i in o["intermediate"]],
                **{kind: [{"frame": number_of[i], "regions": boxes} for i, boxes in o[kind].items()] for kind in KINDS},
            }
        results.append(result)
    return {"name": name, "description": description, "operations": results}


def places(findings):
    """`#2 at 0,0 960x1080 and 3 more`, frame by frame."""
    texts = []
    for finding in findings:
        x, y, w, h = finding["regions"][0]
        more = len(finding["regions"]) - 1
        texts.append(f"#{finding['frame']} at {x},{y} {w}x{h}" + (f" and {more} more" if more else ""))
    return ", ".join(texts)


def summary(out, results):
    """summary.json and summary.txt, which is also printed."""
    with open(f"{out}/summary.json", "w") as file:
        json.dump(results, file, indent=1)
    lines = []
    for scenario in results:
        lines.append(f"\n{scenario['name']}: {scenario['description']}")
        lines.append(f"  {'#':>2} {'operation':18}{'':8}{'frames':>6} {'first ms':>9} {'final ms':>9}  findings")
        for operation in scenario["operations"]:
            several = len(operation["commands"]) > 1
            for build, values in operation["builds"].items():
                findings = []
                for kind in KINDS:
                    if values[kind]:
                        findings.append(f"{kind.upper()} {places(values[kind])}")
                if values["intermediate"]:
                    findings.append(f"between #{',#'.join(map(str, values['intermediate']))}")
                if not values["frames"]:
                    findings.append("nothing changed")
                if several and (values["flicker"] or values["intermediate"]):
                    findings.append("(several commands: pictures in between and going back are expected)")
                first, final = ("-" if values[k] is None else f"{values[k]:.1f}" for k in ("first_change_ms", "final_ms"))
                lines.append(f"  {operation['number']:>2} {operation['operation']:18}{build if len(operation['builds']) > 1 else '':8}"
                             f"{values['frames']:>6} {first:>9} {final:>9}  {'; '.join(findings)}")
    text = "\n".join(lines).strip() + "\n"
    with open(f"{out}/summary.txt", "w") as file:
        file.write(text)
    print(text)
    print(f"sheets, videos and summary.txt are in {out}")
