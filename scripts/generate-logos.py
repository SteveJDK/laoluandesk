#!/usr/bin/env python3
"""
Generate complete Day (Light) and Night (Dark) logo & app icon suite for laoluandesk
across Flutter UI, macOS, Windows, Arch/Linux, Android (-night & adaptive/monochrome),
system tray icons, and GitHub README assets.
"""
import base64
import io
import os
import sys
from collections import deque
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parent.parent


def extract_clean_crest_rgba(src_img: Image.Image) -> Image.Image:
    """Unmatte white background + outer drop shadow cleanly into crisp RGBA."""
    im = src_img.convert("RGBA")
    w, h = im.size
    px = im.load()

    # 1. Flood-fill exterior light pixels reachable from image border
    visited = bytearray(w * h)
    q = deque()
    for x in range(w):
        q.append((x, 0))
        q.append((x, h - 1))
    for y in range(h):
        q.append((0, y))
        q.append((w - 1, y))

    def is_bg_candidate(r: int, g: int, b: int, a: int) -> bool:
        if a < 16:
            return True
        mn = min(r, g, b)
        mx = max(r, g, b)
        sat = mx - mn
        # Pure white background or neutral gray drop-shadow outside the gold/black crest
        if mn >= 232 and sat <= 24:
            return True
        if mn >= 155 and sat <= 16:
            return True
        return False

    while q:
        x, y = q.popleft()
        idx = y * w + x
        if visited[idx]:
            continue
        r, g, b, a = px[x, y]
        if not is_bg_candidate(r, g, b, a):
            continue
        visited[idx] = 1
        if x > 0 and not visited[idx - 1]:
            q.append((x - 1, y))
        if x + 1 < w and not visited[idx + 1]:
            q.append((x + 1, y))
        if y > 0 and not visited[idx - w]:
            q.append((x, y - 1))
        if y + 1 < h and not visited[idx + w]:
            q.append((x, y + 1))

    # 2. Build anti-aliased alpha & unmatte white halo on boundary pixels
    out = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    opx = out.load()
    for y in range(h):
        row = y * w
        for x in range(w):
            idx = row + x
            r, g, b, a = px[x, y]
            if visited[idx]:
                # Keep subtle soft ambient shadow near solid edge? No, completely clean transparent cut!
                opx[x, y] = (0, 0, 0, 0)
            else:
                # Check if adjacent to exterior background -> unmatte white halo
                near_bg = (
                    (x > 0 and visited[idx - 1])
                    or (x + 1 < w and visited[idx + 1])
                    or (y > 0 and visited[idx - w])
                    or (y + 1 < h and visited[idx + w])
                )
                if near_bg:
                    lum = (r + g + b) / 3.0
                    sat = max(r, g, b) - min(r, g, b)
                    if lum > 200 and sat < 30:
                        # Soft anti-aliased edge against white
                        alpha = int(max(0.0, min(1.0, (255.0 - lum) / 70.0)) * 255)
                        if alpha > 8:
                            af = alpha / 255.0
                            ur = int(max(0, min(255, (r - 255 * (1 - af)) / af)))
                            ug = int(max(0, min(255, (g - 255 * (1 - af)) / af)))
                            ub = int(max(0, min(255, (b - 255 * (1 - af)) / af)))
                            opx[x, y] = (ur, ug, ub, alpha)
                        continue
                opx[x, y] = (r, g, b, a)

    # Crop tight bounding box and center onto square 1024x1024 canvas with clean margin
    bbox = out.getbbox()
    if bbox:
        cropped = out.crop(bbox)
    else:
        cropped = out
    canvas = Image.new("RGBA", (1024, 1024), (0, 0, 0, 0))
    target_max = 948
    scale = min(target_max / cropped.width, target_max / cropped.height)
    nw, nh = int(round(cropped.width * scale)), int(round(cropped.height * scale))
    resized = cropped.resize((nw, nh), Image.Resampling.LANCZOS)
    canvas.paste(resized, ((1024 - nw) // 2, (1024 - nh) // 2), resized)
    return canvas


def build_day_crest_rgba(night_rgba: Image.Image) -> Image.Image:
    """
    Create the matching Day / Light Mode crest:
    Preserves 100% of the exact 3D metallic gold hexagonal frame, corner filigree,
    and black-sumi + gold-leaf '老乱' calligraphy strokes, while transforming the
    cool dark slate-blue hexagonal backplate into a warm imperial ivory-jade backplate.
    """
    w, h = night_rgba.size
    src = night_rgba.copy()
    px = src.load()

    # Build mask of cool slate-blue inner backplate pixels:
    # In the original logo:
    # - Slate-blue backplate has B > R + 4 (cool blue-gray: R~26..52, G~35..64, B~42..76)
    # - Gold frame & gold foil have R > B + 12 (warm gold)
    # - Black ink strokes are neutral very dark (R,G,B < 30, |B - R| <= 5)
    mask = Image.new("L", (w, h), 0)
    mpx = mask.load()
    cx, cy = w / 2.0, h / 2.0
    for y in range(h):
        for x in range(w):
            r, g, b, a = px[x, y]
            if a < 200:
                continue
            coolness = b - r
            warmth = r - b
            lum = 0.299 * r + 0.587 * g + 0.114 * b
            # Normalized hexagonal distance from center (inner backplate lies within hex radius < 0.41*w)
            dx = abs(x - cx) / w
            dy = abs(y - cy) / h
            hex_r = max(dx * 1.12, dx * 0.56 + dy * 0.95)
            if hex_r > 0.415:
                continue
            if coolness >= 5 and 20 <= lum <= 88 and warmth < 0:
                strength = min(255, int((coolness - 3) * 34))
                mpx[x, y] = strength

    # Slightly smooth mask for natural anti-aliased transitions around brush shadows & filigree
    mask_smooth = mask.filter(ImageFilter.GaussianBlur(radius=1.2))
    ms_px = mask_smooth.load()

    out = night_rgba.copy()
    opx = out.load()
    for y in range(h):
        for x in range(w):
            m = ms_px[x, y]
            if m == 0:
                continue
            r, g, b, a = opx[x, y]
            t = m / 255.0
            # Subtle radial warm ivory-parchment gradient (#F7F3EA center -> #E5DCCB outer)
            dist = (((x - cx) / (w * 0.42)) ** 2 + ((y - cy) / (h * 0.42)) ** 2) ** 0.5
            dist = min(1.0, dist)
            # Preserve subtle micro-texture/shadow variation from original lum
            orig_lum = (0.299 * r + 0.587 * g + 0.114 * b)
            shade = max(-18.0, min(10.0, (orig_lum - 44.0) * 0.65))
            ir = int(max(0, min(255, (247 - 18 * dist) + shade)))
            ig = int(max(0, min(255, (242 - 20 * dist) + shade)))
            ib = int(max(0, min(255, (231 - 24 * dist) + shade)))
            nr = int(round(r * (1.0 - t) + ir * t))
            ng = int(round(g * (1.0 - t) + ig * t))
            nb = int(round(b * (1.0 - t) + ib * t))
            opx[x, y] = (nr, ng, nb, a)
    return out


def build_monochrome_silhouette(crest_rgba: Image.Image, color=(255, 255, 255)) -> Image.Image:
    """Build crisp high-contrast monochrome glyph for Android notification/Material You & macOS tray."""
    w, h = crest_rgba.size
    px = crest_rgba.load()
    out = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    opx = out.load()
    cr, cg, cb = color
    for y in range(h):
        for x in range(w):
            r, g, b, a = px[x, y]
            if a < 24:
                continue
            coolness = b - r
            lum = 0.299 * r + 0.587 * g + 0.114 * b
            # Punch out the slate-blue inner backplate so the hexagonal frame + "老乱" calligraphy pop cleanly!
            if coolness >= 6 and 22 <= lum <= 85:
                continue
            opx[x, y] = (cr, cg, cb, a)
    return out


def make_squircle_card(crest: Image.Image, bg_top, bg_bot, border_rgb, size=1024, pad_ratio=0.07) -> Image.Image:
    """Compose crest onto a macOS/Android rounded squircle tile with subtle gradient & border."""
    card = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    margin = int(size * pad_ratio)
    box_w = size - 2 * margin
    radius = int(box_w * 0.225)

    grad = Image.new("RGBA", (box_w, box_w), (0, 0, 0, 0))
    gpx = grad.load()
    for y in range(box_w):
        t = y / max(1, box_w - 1)
        r = int(bg_top[0] * (1 - t) + bg_bot[0] * t)
        g = int(bg_top[1] * (1 - t) + bg_bot[1] * t)
        b = int(bg_top[2] * (1 - t) + bg_bot[2] * t)
        for x in range(box_w):
            gpx[x, y] = (r, g, b, 255)

    mask = Image.new("L", (box_w, box_w), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, box_w - 1, box_w - 1], radius=radius, fill=255)

    # Soft drop shadow
    shadow = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    s_mask = Image.new("L", (box_w, box_w), 0)
    ImageDraw.Draw(s_mask).rounded_rectangle([0, 0, box_w - 1, box_w - 1], radius=radius, fill=110)
    shadow.paste((0, 0, 0, 140), (margin, margin + int(size * 0.015)), s_mask)
    shadow = shadow.filter(ImageFilter.GaussianBlur(radius=size * 0.02))
    card = Image.alpha_composite(card, shadow)

    tile = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    tile.paste(grad, (margin, margin), mask)
    draw = ImageDraw.Draw(tile)
    draw.rounded_rectangle(
        [margin, margin, margin + box_w - 1, margin + box_w - 1],
        radius=radius,
        outline=(*border_rgb, 150),
        width=max(2, size // 180),
    )
    card = Image.alpha_composite(card, tile)

    emblem_sz = int(box_w * 0.90)
    em = crest.resize((emblem_sz, emblem_sz), Image.Resampling.LANCZOS)
    pos = ((size - emblem_sz) // 2, (size - emblem_sz) // 2)
    card.paste(em, pos, em)
    return card


def make_circle_card(crest: Image.Image, bg_top, bg_bot, border_rgb, size=512) -> Image.Image:
    card = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    grad = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    gpx = grad.load()
    for y in range(size):
        t = y / max(1, size - 1)
        r = int(bg_top[0] * (1 - t) + bg_bot[0] * t)
        g = int(bg_top[1] * (1 - t) + bg_bot[1] * t)
        b = int(bg_top[2] * (1 - t) + bg_bot[2] * t)
        for x in range(size):
            gpx[x, y] = (r, g, b, 255)
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).ellipse([2, 2, size - 3, size - 3], fill=255)
    card.paste(grad, (0, 0), mask)
    ImageDraw.Draw(card).ellipse([2, 2, size - 3, size - 3], outline=(*border_rgb, 170), width=max(2, size // 128))
    em_sz = int(size * 0.82)
    em = crest.resize((em_sz, em_sz), Image.Resampling.LANCZOS)
    card.paste(em, ((size - em_sz) // 2, (size - em_sz) // 2), em)
    return card


def load_font(size: int):
    candidates = [
        "/usr/share/fonts/noto/NotoSans-Bold.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Bold.ttf",
    ]
    for p in candidates:
        if os.path.exists(p):
            return ImageFont.truetype(p, size)
    return ImageFont.load_default()


def make_horizontal_banner(crest: Image.Image, dark_mode: bool, width=780, height=180) -> Image.Image:
    """Create crisp horizontal header banner (rendered in Flutter loadLogo() max 300x60 @3x)."""
    banner = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    icon_h = int(height * 0.94)
    ic = crest.resize((icon_h, icon_h), Image.Resampling.LANCZOS)
    font = load_font(int(height * 0.44))
    sub_font = load_font(int(height * 0.16))

    tmp_draw = ImageDraw.Draw(banner)
    title = "laoluandesk"
    sub = "LAN  •  TAILSCALE  •  P2P"
    tb = tmp_draw.textbbox((0, 0), title, font=font)
    sb = tmp_draw.textbbox((0, 0), sub, font=sub_font)
    tw, th = tb[2] - tb[0], tb[3] - tb[1]
    sw, sh = sb[2] - sb[0], sb[3] - sb[1]

    gap = int(height * 0.16)
    total_w = icon_h + gap + max(tw, sw)
    start_x = max(8, (width - total_w) // 2)
    ic_y = (height - icon_h) // 2
    banner.paste(ic, (start_x, ic_y), ic)

    tx = start_x + icon_h + gap
    ty = int(height * 0.17) - tb[1]
    sy = int(height * 0.69) - sb[1]

    draw = ImageDraw.Draw(banner)
    if dark_mode:
        title_fill = (242, 224, 182, 255)   # Champagne gold-ivory for dark UI
        sub_fill = (196, 162, 98, 225)      # Warm metallic gold subtitle
    else:
        title_fill = (28, 35, 45, 255)      # Deep obsidian ink for light UI
        sub_fill = (154, 118, 52, 235)      # Antique bronze-gold subtitle

    draw.text((tx, ty), title, font=font, fill=title_fill)
    draw.text((tx + 2, sy), sub, font=sub_font, fill=sub_fill)
    # Trim horizontal transparent padding tightly so BoxFit.contain fills cleanly
    bbox = banner.getbbox()
    if bbox:
        pad = 12
        banner = banner.crop((max(0, bbox[0] - pad), 0, min(width, bbox[2] + pad), height))
    return banner


def make_adaptive_svg(day_png: Image.Image, night_png: Image.Image, size: int = 512) -> str:
    """Create SVG that automatically switches between Day and Night crests via prefers-color-scheme."""
    d_buf = io.BytesIO()
    n_buf = io.BytesIO()
    day_png.resize((size, size), Image.Resampling.LANCZOS).save(d_buf, format="PNG", optimize=True)
    night_png.resize((size, size), Image.Resampling.LANCZOS).save(n_buf, format="PNG", optimize=True)
    d_b64 = base64.b64encode(d_buf.getvalue()).decode("ascii")
    n_b64 = base64.b64encode(n_buf.getvalue()).decode("ascii")
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" width="{size}" height="{size}">
  <style>
    .day {{ display: inline; }}
    .night {{ display: none; }}
    @media (prefers-color-scheme: dark) {{
      .day {{ display: none; }}
      .night {{ display: inline; }}
    }}
  </style>
  <image class="day" width="{size}" height="{size}" href="data:image/png;base64,{d_b64}"/>
  <image class="night" width="{size}" height="{size}" href="data:image/png;base64,{n_b64}"/>
</svg>
"""


def save_ico(img: Image.Image, path: Path):
    sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    img.resize((256, 256), Image.Resampling.LANCZOS).save(path, format="ICO", sizes=sizes)


def main():
    src_path = Path(sys.argv[1]) if len(sys.argv) > 1 else (ROOT.parent / "_logo_src" / "upload_1.png")
    if not src_path.exists():
        raise SystemExit(f"Source logo not found: {src_path}")

    raw = Image.open(src_path)
    print(f"Loaded source logo: {src_path} ({raw.size}, {raw.mode})")

    night_crest = extract_clean_crest_rgba(raw)
    if len(sys.argv) > 2 and Path(sys.argv[2]).exists():
        print(f"Using explicit Day logo source: {sys.argv[2]}")
        day_crest = extract_clean_crest_rgba(Image.open(sys.argv[2]))
    else:
        day_crest = build_day_crest_rgba(night_crest)

    # 1. Core res/ PNGs & Day/Night crests
    res_dir = ROOT / "res"
    night_crest.resize((512, 512), Image.Resampling.LANCZOS).save(res_dir / "logo_dark.png", optimize=True)
    day_crest.resize((512, 512), Image.Resampling.LANCZOS).save(res_dir / "logo_light.png", optimize=True)

    # App desktop icon (the iconic hexagonal crest directly fills 1024x1024 cleanly!)
    night_crest.save(res_dir / "icon.png", optimize=True)
    night_crest.resize((256, 256), Image.Resampling.LANCZOS).save(res_dir / "128x128@2x.png", optimize=True)
    night_crest.resize((128, 128), Image.Resampling.LANCZOS).save(res_dir / "128x128.png", optimize=True)
    night_crest.resize((64, 64), Image.Resampling.LANCZOS).save(res_dir / "64x64.png", optimize=True)
    night_crest.resize((32, 32), Image.Resampling.LANCZOS).save(res_dir / "32x32.png", optimize=True)

    # Day/Night SVGs
    svg_256 = make_adaptive_svg(day_crest, night_crest, 256)
    for svg_name in ["scalable.svg", "logo.svg", "logo-header.svg", "design.svg"]:
        (res_dir / svg_name).write_text(svg_256, encoding="utf-8")

    # 2. macOS AppIcon.icns & Day/Night Menu Bar Tray Icons
    mac_dark_card = make_squircle_card(night_crest, (26, 33, 42), (17, 22, 29), (198, 160, 89), size=1024)
    mac_light_card = make_squircle_card(day_crest, (248, 244, 235), (233, 225, 210), (192, 152, 82), size=1024)
    mac_dark_card.save(res_dir / "mac-icon.png", optimize=True)
    mac_dark_card.save(res_dir / "mac-icon-dark.png", optimize=True)
    mac_light_card.save(res_dir / "mac-icon-light.png", optimize=True)
    mac_dark_card.save(ROOT / "flutter/macos/Runner/AppIcon.icns", format="ICNS")

    mono_black = build_monochrome_silhouette(night_crest, (0, 0, 0))
    mono_white = build_monochrome_silhouette(night_crest, (255, 255, 255))
    mono_black.resize((60, 60), Image.Resampling.LANCZOS).save(res_dir / "mac-tray-dark-x2.png", optimize=True)
    mono_white.resize((48, 48), Image.Resampling.LANCZOS).save(res_dir / "mac-tray-light-x2.png", optimize=True)

    # 3. Windows .ico & Portable Splash Label
    save_ico(night_crest, res_dir / "icon.ico")
    save_ico(night_crest, res_dir / "tray-icon.ico")
    save_ico(night_crest, ROOT / "flutter/windows/runner/resources/app_icon.ico")

    label = make_horizontal_banner(day_crest, dark_mode=False, width=384, height=128).resize(
        (96, 32), Image.Resampling.LANCZOS
    )
    bg_label = Image.new("RGBA", (96, 32), (245, 242, 235, 255))
    lx = (96 - label.width) // 2
    bg_label.paste(label, (max(0, lx), 0), label)
    bg_label.convert("P", palette=Image.Palette.ADAPTIVE).save(ROOT / "libs/portable/src/res/label.png")

    # 4. Flutter UI Assets (Day/Night banners + Day/Night icons)
    f_assets = ROOT / "flutter/assets"
    banner_dark = make_horizontal_banner(night_crest, dark_mode=True, width=780, height=180)
    banner_light = make_horizontal_banner(day_crest, dark_mode=False, width=780, height=180)
    banner_dark.save(f_assets / "logo_dark.png", optimize=True)
    banner_light.save(f_assets / "logo_light.png", optimize=True)
    banner_dark.save(f_assets / "logo.png", optimize=True)

    night_crest.resize((256, 256), Image.Resampling.LANCZOS).save(f_assets / "icon_dark.png", optimize=True)
    day_crest.resize((256, 256), Image.Resampling.LANCZOS).save(f_assets / "icon_light.png", optimize=True)
    night_crest.resize((256, 256), Image.Resampling.LANCZOS).save(f_assets / "icon.png", optimize=True)
    save_ico(night_crest, f_assets / "icon.ico")
    (f_assets / "icon.svg").write_text(svg_256, encoding="utf-8")

    # 5. Android Day (mipmap-*) & Night (mipmap-night-*) Launcher, Adaptive, Monochrome & Notification Icons
    and_res = ROOT / "flutter/android/app/src/main/res"
    densities = [
        ("mdpi", 48, 108, 24),
        ("hdpi", 72, 162, 36),
        ("xhdpi", 96, 216, 48),
        ("xxhdpi", 144, 324, 72),
        ("xxxhdpi", 192, 432, 96),
    ]
    day_sq = make_squircle_card(day_crest, (246, 241, 232), (232, 224, 209), (192, 152, 82), size=512, pad_ratio=0.04)
    day_rd = make_circle_card(day_crest, (246, 241, 232), (232, 224, 209), (192, 152, 82), size=512)
    night_sq = make_squircle_card(night_crest, (26, 33, 42), (17, 22, 29), (198, 160, 89), size=512, pad_ratio=0.04)
    night_rd = make_circle_card(night_crest, (26, 33, 42), (17, 22, 29), (198, 160, 89), size=512)

    # Adaptive 108dp canvas: safe zone is inner 66/108 (~61.1%), use 65% so hexagon + brush tips never clip!
    def make_adaptive_fg(src_rgba: Image.Image, fg_px: int) -> Image.Image:
        canvas = Image.new("RGBA", (fg_px, fg_px), (0, 0, 0, 0))
        inner = int(round(fg_px * 0.65))
        em = src_rgba.resize((inner, inner), Image.Resampling.LANCZOS)
        off = (fg_px - inner) // 2
        canvas.paste(em, (off, off), em)
        return canvas

    for name, launcher_px, fg_px, stat_px in densities:
        d_dir = and_res / f"mipmap-{name}"
        n_dir = and_res / f"mipmap-night-{name}"
        d_dir.mkdir(parents=True, exist_ok=True)
        n_dir.mkdir(parents=True, exist_ok=True)

        # Day mode default mipmaps
        day_sq.resize((launcher_px, launcher_px), Image.Resampling.LANCZOS).save(d_dir / "ic_launcher.png", optimize=True)
        day_rd.resize((launcher_px, launcher_px), Image.Resampling.LANCZOS).save(d_dir / "ic_launcher_round.png", optimize=True)
        make_adaptive_fg(day_crest, fg_px).save(d_dir / "ic_launcher_foreground.png", optimize=True)
        make_adaptive_fg(mono_white, fg_px).save(d_dir / "ic_launcher_monochrome.png", optimize=True)
        mono_white.resize((stat_px, stat_px), Image.Resampling.LANCZOS).save(d_dir / "ic_stat_logo.png", optimize=True)

        # Night mode mipmaps (-night qualifier)
        night_sq.resize((launcher_px, launcher_px), Image.Resampling.LANCZOS).save(n_dir / "ic_launcher.png", optimize=True)
        night_rd.resize((launcher_px, launcher_px), Image.Resampling.LANCZOS).save(n_dir / "ic_launcher_round.png", optimize=True)
        make_adaptive_fg(night_crest, fg_px).save(n_dir / "ic_launcher_foreground.png", optimize=True)

    # 6. iOS AppIcon set (keep repo consistent if anyone builds iOS too)
    ios_dir = ROOT / "flutter/ios/Runner/Assets.xcassets/AppIcon.appiconset"
    if ios_dir.exists():
        ios_flat = Image.new("RGB", (1024, 1024), (22, 28, 36))
        em = night_crest.resize((900, 900), Image.Resampling.LANCZOS)
        ios_flat.paste(em, (62, 62), em)
        for png in ios_dir.glob("Icon-App-*.png"):
            with Image.open(png) as old_im:
                sz = old_im.size
            ios_flat.resize(sz, Image.Resampling.LANCZOS).save(png, optimize=True)

    print("SUCCESS: Generated full Day/Night logo & icon suite across all platforms!")


if __name__ == "__main__":
    main()
