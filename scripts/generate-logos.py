#!/usr/bin/env python3
"""
Generate complete Day (Light) and Night (Dark) logo & app icon suite for laoluandesk
across Flutter UI, macOS, Windows, Arch/Linux, Android (-night & adaptive/monochrome),
system tray icons, and GitHub README assets from authentic 2K Day & Night RGBA artworks.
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
    """
    Normalize 2K source crest into a crisp, centered 1024x1024 RGBA badge.
    - When the source already carries native alpha transparency (corners alpha < 16),
      preserve 100% of interior RGB + dry-brush飞白 details untouched (no RGB flood-fill
      that could touch white-jade interiors in day.png), cleaning only faint <22 alpha dust.
    - Falls back to border light-background unmatting only for opaque RGB inputs.
    """
    im = src_img.convert("RGBA")
    w, h = im.size
    px = im.load()

    corner_alphas = [px[0, 0][3], px[w - 1, 0][3], px[0, h - 1][3], px[w - 1, h - 1][3]]
    has_native_alpha = max(corner_alphas) < 16

    out = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    opx = out.load()

    if has_native_alpha:
        for y in range(h):
            for x in range(w):
                r, g, b, a = px[x, y]
                if a < 22:
                    continue
                elif a < 44:
                    na = int(round((a - 22) / 22.0 * a))
                    if na > 0:
                        opx[x, y] = (r, g, b, na)
                else:
                    opx[x, y] = (r, g, b, a)
    else:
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
            return (mn >= 232 and sat <= 24) or (mn >= 155 and sat <= 16)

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

        for y in range(h):
            row = y * w
            for x in range(w):
                idx = row + x
                if not visited[idx]:
                    opx[x, y] = px[x, y]

    # Crop to alpha >= 24 bounding box so Night & Day crests share identical visual scale
    a_mask = out.getchannel("A").point(lambda v: 255 if v >= 24 else 0)
    bbox = a_mask.getbbox() or out.getbbox()
    cropped = out.crop(bbox) if bbox else out

    canvas = Image.new("RGBA", (1024, 1024), (0, 0, 0, 0))
    target_max = 956
    scale = min(target_max / cropped.width, target_max / cropped.height)
    nw, nh = int(round(cropped.width * scale)), int(round(cropped.height * scale))
    resized = cropped.resize((nw, nh), Image.Resampling.LANCZOS)
    canvas.paste(resized, ((1024 - nw) // 2, (1024 - nh) // 2), resized)
    return canvas


def build_monochrome_silhouette(day_crest_rgba: Image.Image, color=(255, 255, 255)) -> Image.Image:
    """
    Extract crisp high-contrast monochrome glyph (double-hexagon fretwork frame + '老乱' calligraphy)
    by punching out the bright neutral white-jade interior backplate of day_crest_rgba.
    """
    w, h = day_crest_rgba.size
    px = day_crest_rgba.load()
    out = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    opx = out.load()
    cr, cg, cb = color
    for y in range(h):
        for x in range(w):
            r, g, b, a = px[x, y]
            if a < 24:
                continue
            lum = 0.299 * r + 0.587 * g + 0.114 * b
            sat = max(r, g, b) - min(r, g, b)
            warmth = r - b
            # White-jade backplate has high luminance (>215) and low saturation/warmth
            if lum >= 226 and sat <= 18 and warmth <= 16:
                continue
            if lum >= 212 and sat <= 26 and warmth <= 22:
                # Smooth anti-aliased transition at fretwork / calligraphy borders
                t_lum = max(0.0, min(1.0, (226.0 - lum) / 14.0))
                t_sat = max(0.0, min(1.0, (sat - 16.0) / 10.0))
                keep = max(t_lum, t_sat)
                na = int(round(a * keep))
                if na >= 16:
                    opx[x, y] = (cr, cg, cb, na)
                continue
            opx[x, y] = (cr, cg, cb, a)
    return out


def make_squircle_card(crest: Image.Image, bg_top, bg_bot, border_rgb, size=1024, pad_ratio=0.07) -> Image.Image:
    """Compose crest onto a rounded squircle tile with subtle gradient & gold border."""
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
    em_sz = int(size * 0.84)
    em = crest.resize((em_sz, em_sz), Image.Resampling.LANCZOS)
    card.paste(em, ((size - em_sz) // 2, (size - em_sz) // 2), em)
    return card


def make_macos_dock_badge(crest: Image.Image, size=1024, badge_px=900) -> Image.Image:
    """Place sculptural hexagonal crest directly on macOS 1024x1024 Dock grid with soft drop shadow."""
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    em = crest.resize((badge_px, badge_px), Image.Resampling.LANCZOS)
    off = (size - badge_px) // 2

    # Subtle macOS HIG ambient drop shadow behind the hexagonal shield
    alpha = em.getchannel("A")
    shadow = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    s_alpha = alpha.point(lambda a: int(a * 0.42))
    shadow.paste((0, 0, 0, 255), (off, off + int(size * 0.016)), s_alpha)
    shadow = shadow.filter(ImageFilter.GaussianBlur(radius=size * 0.018))

    canvas = Image.alpha_composite(canvas, shadow)
    canvas.paste(em, (off, off), em)
    return canvas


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
    icon_h = int(height * 0.96)
    ic = crest.resize((icon_h, icon_h), Image.Resampling.LANCZOS)
    font = load_font(int(height * 0.44))
    sub_font = load_font(int(height * 0.16))

    tmp_draw = ImageDraw.Draw(banner)
    title = "laoluandesk"
    sub = "LAN  •  TAILSCALE  •  P2P"
    tb = tmp_draw.textbbox((0, 0), title, font=font)
    sb = tmp_draw.textbbox((0, 0), sub, font=sub_font)
    tw = tb[2] - tb[0]
    sw = sb[2] - sb[0]

    gap = int(height * 0.15)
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

    bbox = banner.getbbox()
    if bbox:
        pad = 12
        banner = banner.crop((max(0, bbox[0] - pad), 0, min(width, bbox[2] + pad), height))
    return banner


def make_universal_svg(png_img: Image.Image, size: int = 512) -> str:
    """
    Create universally compatible SVG (works in KDE QtSvg SVG 1.2 Tiny, GNOME librsvg,
    flutter_svg, and all browsers via both xlink:href and href).
    """
    buf = io.BytesIO()
    png_img.resize((size, size), Image.Resampling.LANCZOS).save(buf, format="PNG", optimize=True)
    b64 = base64.b64encode(buf.getvalue()).decode("ascii")
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" '
        f'xmlns:xlink="http://www.w3.org/1999/xlink" '
        f'viewBox="0 0 {size} {size}" width="{size}" height="{size}">\n'
        f'  <image width="{size}" height="{size}" '
        f'xlink:href="data:image/png;base64,{b64}" '
        f'href="data:image/png;base64,{b64}"/>\n'
        f'</svg>\n'
    )


def save_ico(img: Image.Image, path: Path):
    sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    img.resize((256, 256), Image.Resampling.LANCZOS).save(path, format="ICO", sizes=sizes)


def main():
    night_path = Path(sys.argv[1]) if len(sys.argv) > 1 else (ROOT.parent / "_logo_src" / "night.png")
    day_path = Path(sys.argv[2]) if len(sys.argv) > 2 else (ROOT.parent / "_logo_src" / "day.png")
    if not night_path.exists():
        raise SystemExit(f"Night source logo not found: {night_path}")
    if not day_path.exists():
        raise SystemExit(f"Day source logo not found: {day_path}")

    raw_night = Image.open(night_path)
    raw_day = Image.open(day_path)
    print(f"Loaded Night source: {night_path} ({raw_night.size}, {raw_night.mode})")
    print(f"Loaded Day source:   {day_path} ({raw_day.size}, {raw_day.mode})")

    night_crest = extract_clean_crest_rgba(raw_night)
    day_crest = extract_clean_crest_rgba(raw_day)

    # 1. Core res/ PNGs & Day/Night crests (for GitHub README <picture> & Linux hicolor icons)
    res_dir = ROOT / "res"
    night_crest.resize((512, 512), Image.Resampling.LANCZOS).save(res_dir / "logo_dark.png", optimize=True)
    day_crest.resize((512, 512), Image.Resampling.LANCZOS).save(res_dir / "logo_light.png", optimize=True)

    # Linux desktop icon sizes (512, 256, 128, 64, 32)
    night_crest.resize((512, 512), Image.Resampling.LANCZOS).save(res_dir / "icon.png", optimize=True)
    night_crest.resize((256, 256), Image.Resampling.LANCZOS).save(res_dir / "128x128@2x.png", optimize=True)
    night_crest.resize((128, 128), Image.Resampling.LANCZOS).save(res_dir / "128x128.png", optimize=True)
    night_crest.resize((64, 64), Image.Resampling.LANCZOS).save(res_dir / "64x64.png", optimize=True)
    night_crest.resize((32, 32), Image.Resampling.LANCZOS).save(res_dir / "32x32.png", optimize=True)

    # Universal SVGs (compatible with KDE QtSvg, GNOME librsvg, and flutter_svg)
    svg_512 = make_universal_svg(night_crest, 512)
    for svg_name in ["scalable.svg", "logo.svg", "logo-header.svg", "design.svg"]:
        (res_dir / svg_name).write_text(svg_512, encoding="utf-8")

    # 2. macOS AppIcon.icns & Day/Night Menu Bar Tray Icons
    mac_dark_badge = make_macos_dock_badge(night_crest, size=1024, badge_px=900)
    mac_light_badge = make_macos_dock_badge(day_crest, size=1024, badge_px=900)
    mac_dark_badge.save(res_dir / "mac-icon.png", optimize=True)
    mac_dark_badge.save(res_dir / "mac-icon-dark.png", optimize=True)
    mac_light_badge.save(res_dir / "mac-icon-light.png", optimize=True)
    mac_dark_badge.save(ROOT / "flutter/macos/Runner/AppIcon.icns", format="ICNS")

    mono_black = build_monochrome_silhouette(day_crest, (0, 0, 0))
    mono_white = build_monochrome_silhouette(day_crest, (255, 255, 255))
    mono_black.resize((60, 60), Image.Resampling.LANCZOS).save(res_dir / "mac-tray-dark-x2.png", optimize=True)
    mono_white.resize((48, 48), Image.Resampling.LANCZOS).save(res_dir / "mac-tray-light-x2.png", optimize=True)

    # 3. Windows .ico & Portable Splash Label
    save_ico(night_crest, res_dir / "icon.ico")
    save_ico(night_crest, res_dir / "tray-icon.ico")
    save_ico(night_crest, ROOT / "flutter/windows/runner/resources/app_icon.ico")

    label = make_horizontal_banner(day_crest, dark_mode=False, width=384, height=128).resize(
        (96, 32), Image.Resampling.LANCZOS
    )
    bg_label = Image.new("RGBA", (96, 32), (245, 244, 236, 255))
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
    (f_assets / "icon.svg").write_text(make_universal_svg(night_crest, 256), encoding="utf-8")

    # 5. Android Day (mipmap-*) & Night (mipmap-night-*) Launcher, Adaptive, Monochrome & Notification Icons
    and_res = ROOT / "flutter/android/app/src/main/res"
    densities = [
        ("mdpi", 48, 108, 24),
        ("hdpi", 72, 162, 36),
        ("xhdpi", 96, 216, 48),
        ("xxhdpi", 144, 324, 72),
        ("xxxhdpi", 192, 432, 96),
    ]
    day_sq = make_squircle_card(day_crest, (246, 245, 237), (235, 231, 219), (196, 158, 86), size=512, pad_ratio=0.04)
    day_rd = make_circle_card(day_crest, (246, 245, 237), (235, 231, 219), (196, 158, 86), size=512)
    night_sq = make_squircle_card(night_crest, (35, 42, 48), (22, 27, 32), (198, 160, 89), size=512, pad_ratio=0.04)
    night_rd = make_circle_card(night_crest, (35, 42, 48), (22, 27, 32), (198, 160, 89), size=512)

    # Adaptive 108dp canvas: safe zone is inner 66/108 (~61.1%), use 66% so hexagon + brush tips never clip!
    def make_adaptive_fg(src_rgba: Image.Image, fg_px: int) -> Image.Image:
        canvas = Image.new("RGBA", (fg_px, fg_px), (0, 0, 0, 0))
        inner = int(round(fg_px * 0.66))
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

    # 6. iOS AppIcon set (keep repo consistent)
    ios_dir = ROOT / "flutter/ios/Runner/Assets.xcassets/AppIcon.appiconset"
    if ios_dir.exists():
        ios_flat = Image.new("RGB", (1024, 1024), (26, 32, 37))
        em = night_crest.resize((900, 900), Image.Resampling.LANCZOS)
        ios_flat.paste(em, (62, 62), em)
        for png in ios_dir.glob("Icon-App-*.png"):
            with Image.open(png) as old_im:
                sz = old_im.size
            ios_flat.resize(sz, Image.Resampling.LANCZOS).save(png, optimize=True)

    print("SUCCESS: Generated full authentic Day/Night '老乱' logo & icon suite across all platforms!")


if __name__ == "__main__":
    main()
