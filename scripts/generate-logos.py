#!/usr/bin/env python3
"""
Generate complete full-bleed transparent Daytime ('老乱' white-jade + gold) logo & app icon suite
for laoluandesk across Flutter UI, macOS, Windows, Arch/Linux, Android (adaptive + full-bleed transparent),
system tray icons, and GitHub README assets.
"""
import base64
import io
import os
import shutil
import sys
from collections import deque
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent


def extract_fullbleed_crest_rgba(src_img: Image.Image, target_max: int = 1016) -> Image.Image:
    """
    Normalize 2K source crest into a full-bleed, 100% transparent-background 1024x1024 RGBA badge
    (target_max=1016 -> 99.2% edge-to-edge fill, zero shrinking, zero background box).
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

    a_mask = out.getchannel("A").point(lambda v: 255 if v >= 24 else 0)
    bbox = a_mask.getbbox() or out.getbbox()
    cropped = out.crop(bbox) if bbox else out

    canvas = Image.new("RGBA", (1024, 1024), (0, 0, 0, 0))
    scale = min(target_max / cropped.width, target_max / cropped.height)
    nw, nh = int(round(cropped.width * scale)), int(round(cropped.height * scale))
    resized = cropped.resize((nw, nh), Image.Resampling.LANCZOS)
    canvas.paste(resized, ((1024 - nw) // 2, (1024 - nh) // 2), resized)
    return canvas


def build_monochrome_silhouette(day_crest_rgba: Image.Image, color=(255, 255, 255)) -> Image.Image:
    """
    Extract crisp high-contrast monochrome glyph (double-hexagon fretwork frame + '老乱' calligraphy)
    by punching out the neutral white-jade interior backplate of day_crest_rgba.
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
            if lum >= 226 and sat <= 18 and warmth <= 16:
                continue
            if lum >= 212 and sat <= 26 and warmth <= 22:
                t_lum = max(0.0, min(1.0, (226.0 - lum) / 14.0))
                t_sat = max(0.0, min(1.0, (sat - 16.0) / 10.0))
                keep = max(t_lum, t_sat)
                na = int(round(a * keep))
                if na >= 16:
                    opx[x, y] = (cr, cg, cb, na)
                continue
            opx[x, y] = (cr, cg, cb, a)
    return out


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


def make_horizontal_banner(crest: Image.Image, dark_text_bg: bool, width=780, height=180) -> Image.Image:
    """Create crisp transparent-background horizontal header banner using the bright Day crest."""
    banner = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    icon_h = height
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

    gap = int(height * 0.14)
    total_w = icon_h + gap + max(tw, sw)
    start_x = max(4, (width - total_w) // 2)
    banner.paste(ic, (start_x, 0), ic)

    tx = start_x + icon_h + gap
    ty = int(height * 0.17) - tb[1]
    sy = int(height * 0.69) - sb[1]

    draw = ImageDraw.Draw(banner)
    if dark_text_bg:
        title_fill = (245, 236, 212, 255)   # Bright warm ivory text for dark UI background
        sub_fill = (212, 175, 106, 235)     # Luminous gold subtitle
    else:
        title_fill = (28, 35, 45, 255)      # Deep obsidian ink text for light UI background
        sub_fill = (154, 118, 52, 235)      # Antique bronze-gold subtitle

    draw.text((tx, ty), title, font=font, fill=title_fill)
    draw.text((tx + 2, sy), sub, font=sub_font, fill=sub_fill)

    bbox = banner.getbbox()
    if bbox:
        pad = 6
        banner = banner.crop((max(0, bbox[0] - pad), 0, min(width, bbox[2] + pad), height))
    return banner


def make_universal_svg(png_img: Image.Image, size: int = 512) -> str:
    """Universal SVG with 100% transparent background (KDE QtSvg, GNOME librsvg, flutter_svg, browsers)."""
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
    day_path = Path(sys.argv[1]) if len(sys.argv) > 1 else (ROOT.parent / "_logo_src" / "day.png")
    if not day_path.exists():
        raise SystemExit(f"Day source logo not found: {day_path}")

    raw_day = Image.open(day_path)
    print(f"Loaded Day source: {day_path} ({raw_day.size}, {raw_day.mode})")

    # 100% transparent background, full-bleed (1016/1024 = 99.2% fill, zero shrinking!)
    day_crest = extract_fullbleed_crest_rgba(raw_day, target_max=1016)

    # 1. Core res/ PNGs (GitHub README & Linux hicolor icons — all unified to bright transparent Day crest!)
    res_dir = ROOT / "res"
    day_512 = day_crest.resize((512, 512), Image.Resampling.LANCZOS)
    day_512.save(res_dir / "logo_light.png", optimize=True)
    day_512.save(res_dir / "logo_dark.png", optimize=True)
    day_512.save(res_dir / "icon.png", optimize=True)

    day_crest.resize((256, 256), Image.Resampling.LANCZOS).save(res_dir / "128x128@2x.png", optimize=True)
    day_crest.resize((128, 128), Image.Resampling.LANCZOS).save(res_dir / "128x128.png", optimize=True)
    day_crest.resize((64, 64), Image.Resampling.LANCZOS).save(res_dir / "64x64.png", optimize=True)
    day_crest.resize((32, 32), Image.Resampling.LANCZOS).save(res_dir / "32x32.png", optimize=True)

    svg_512 = make_universal_svg(day_crest, 512)
    for svg_name in ["scalable.svg", "logo.svg", "logo-header.svg", "design.svg"]:
        (res_dir / svg_name).write_text(svg_512, encoding="utf-8")

    # 2. macOS AppIcon.icns (transparent background, full-bleed Day crest, no box/shrinking!) & Menu Bar Tray
    mac_badge = extract_fullbleed_crest_rgba(raw_day, target_max=1004)
    mac_badge.save(res_dir / "mac-icon.png", optimize=True)
    mac_badge.save(res_dir / "mac-icon-light.png", optimize=True)
    mac_badge.save(res_dir / "mac-icon-dark.png", optimize=True)
    mac_badge.save(ROOT / "flutter/macos/Runner/AppIcon.icns", format="ICNS")

    mono_black = build_monochrome_silhouette(day_crest, (0, 0, 0))
    mono_white = build_monochrome_silhouette(day_crest, (255, 255, 255))
    mono_black.resize((60, 60), Image.Resampling.LANCZOS).save(res_dir / "mac-tray-dark-x2.png", optimize=True)
    mono_white.resize((48, 48), Image.Resampling.LANCZOS).save(res_dir / "mac-tray-light-x2.png", optimize=True)

    # 3. Windows .ico (transparent background, full-bleed Day crest) & Portable Splash Label
    save_ico(day_crest, res_dir / "icon.ico")
    save_ico(day_crest, res_dir / "tray-icon.ico")
    save_ico(day_crest, ROOT / "flutter/windows/runner/resources/app_icon.ico")

    label = make_horizontal_banner(day_crest, dark_text_bg=False, width=384, height=128).resize(
        (96, 32), Image.Resampling.LANCZOS
    )
    bg_label = Image.new("RGBA", (96, 32), (245, 244, 236, 255))
    lx = (96 - label.width) // 2
    bg_label.paste(label, (max(0, lx), 0), label)
    bg_label.convert("P", palette=Image.Palette.ADAPTIVE).save(ROOT / "libs/portable/src/res/label.png")

    # 4. Flutter UI Assets (all unified to full-bleed transparent Day crest!)
    f_assets = ROOT / "flutter/assets"
    banner_dark_ui = make_horizontal_banner(day_crest, dark_text_bg=True, width=780, height=180)
    banner_light_ui = make_horizontal_banner(day_crest, dark_text_bg=False, width=780, height=180)
    banner_dark_ui.save(f_assets / "logo_dark.png", optimize=True)
    banner_light_ui.save(f_assets / "logo_light.png", optimize=True)
    banner_light_ui.save(f_assets / "logo.png", optimize=True)

    day_256 = day_crest.resize((256, 256), Image.Resampling.LANCZOS)
    day_256.save(f_assets / "icon_dark.png", optimize=True)
    day_256.save(f_assets / "icon_light.png", optimize=True)
    day_256.save(f_assets / "icon.png", optimize=True)
    save_ico(day_crest, f_assets / "icon.ico")
    (f_assets / "icon.svg").write_text(make_universal_svg(day_crest, 256), encoding="utf-8")

    # 5. Android Icons:
    # - Remove all mipmap-night-* and values-night/ic_launcher_background.xml so Night mode NEVER overrides
    #   mipmap-anydpi-v26 or shrinks legacy icons on ColorOS/MIUI/OneUI!
    # - Legacy ic_launcher.png & ic_launcher_round.png: 100% transparent full-bleed Day crest (no box/shrinking).
    # - Adaptive ic_launcher_foreground.png: 0.68 of 108dp canvas (= full 72dp visible viewport, verified on OPPO!).
    and_res = ROOT / "flutter/android/app/src/main/res"
    for night_dir in and_res.glob("mipmap-night-*"):
        if night_dir.is_dir():
            shutil.rmtree(night_dir)
    night_bg_xml = and_res / "values-night" / "ic_launcher_background.xml"
    if night_bg_xml.exists():
        night_bg_xml.unlink()

    densities = [
        ("mdpi", 48, 108, 24),
        ("hdpi", 72, 162, 36),
        ("xhdpi", 96, 216, 48),
        ("xxhdpi", 144, 324, 72),
        ("xxxhdpi", 192, 432, 96),
    ]

    def make_adaptive_fg(src_rgba: Image.Image, fg_px: int) -> Image.Image:
        canvas = Image.new("RGBA", (fg_px, fg_px), (0, 0, 0, 0))
        inner = int(round(fg_px * 0.68))
        em = src_rgba.resize((inner, inner), Image.Resampling.LANCZOS)
        off = (fg_px - inner) // 2
        canvas.paste(em, (off, off), em)
        return canvas

    for name, launcher_px, fg_px, stat_px in densities:
        d_dir = and_res / f"mipmap-{name}"
        d_dir.mkdir(parents=True, exist_ok=True)

        full_ic = day_crest.resize((launcher_px, launcher_px), Image.Resampling.LANCZOS)
        full_ic.save(d_dir / "ic_launcher.png", optimize=True)
        full_ic.save(d_dir / "ic_launcher_round.png", optimize=True)
        make_adaptive_fg(day_crest, fg_px).save(d_dir / "ic_launcher_foreground.png", optimize=True)
        make_adaptive_fg(mono_white, fg_px).save(d_dir / "ic_launcher_monochrome.png", optimize=True)
        mono_white.resize((stat_px, stat_px), Image.Resampling.LANCZOS).save(d_dir / "ic_stat_logo.png", optimize=True)

    # 6. iOS AppIcon set (unified to full-bleed Day crest on warm white-jade) & LaunchImage
    ios_dir = ROOT / "flutter/ios/Runner/Assets.xcassets/AppIcon.appiconset"
    if ios_dir.exists():
        ios_flat = Image.new("RGB", (1024, 1024), (245, 244, 236))
        em = day_crest.resize((984, 984), Image.Resampling.LANCZOS)
        ios_flat.paste(em, (20, 20), em)
        for png in ios_dir.glob("Icon-App-*.png"):
            with Image.open(png) as old_im:
                sz = old_im.size
            ios_flat.resize(sz, Image.Resampling.LANCZOS).save(png, optimize=True)

    ios_launch_dir = ROOT / "flutter/ios/Runner/Assets.xcassets/LaunchImage.imageset"
    if ios_launch_dir.exists():
        for fname, px in [("LaunchImage.png", 168), ("LaunchImage@2x.png", 336), ("LaunchImage@3x.png", 504)]:
            day_crest.resize((px, px), Image.Resampling.LANCZOS).save(ios_launch_dir / fname, optimize=True)

    print("SUCCESS: Unified all platforms to full-bleed transparent Daytime '老乱' logo & icons!")


if __name__ == "__main__":
    main()
