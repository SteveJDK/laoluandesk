#!/usr/bin/env python3
"""Generate detailed GitHub Release notes for laoluandesk.

Enforces the repository release-notes standard:
1. Detailed, concrete changes for the current version (from CHANGELOG.md, with
   structured git-commit classification fallback if an unattended release runs
   before CHANGELOG.md was updated).
2. Brief summaries of the 3 most recent prior versions so users can immediately
   see both what changed in the latest build and recent version progression.
3. Multi-platform installation table, unsigned iOS IPA self-signing instructions,
   and a Full Changelog compare link.
"""

from __future__ import annotations

import argparse
import dataclasses
import pathlib
import re
import subprocess
from typing import List, Optional


@dataclasses.dataclass
class ReleaseEntry:
    tag: str
    version: str
    date: str
    summary: str
    body_markdown: str
    highlights: List[str]


SECTION_HEADER_RE = re.compile(
    r"^##\s+(v?(?P<ver>\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?))(?:\s*\((?P<date>[^)]+)\))?\s*$"
)
SUMMARY_LINE_RE = re.compile(r"^>\s*\*\*(?:版本)?摘要\*\*[：:]\s*(.+?)\s*$")
TOP_BULLET_RE = re.compile(r"^-\s+(.+?)\s*$")


def parse_changelog(changelog_path: pathlib.Path) -> List[ReleaseEntry]:
    if not changelog_path.is_file():
        return []
    lines = changelog_path.read_text(encoding="utf-8").splitlines()
    raw_sections: List[tuple[str, str, str, List[str]]] = []
    cur_tag: Optional[str] = None
    cur_ver: Optional[str] = None
    cur_date: str = ""
    cur_lines: List[str] = []

    for line in lines:
        m = SECTION_HEADER_RE.match(line.strip())
        if m:
            if cur_ver is not None:
                raw_sections.append((cur_tag or f"v{cur_ver}", cur_ver, cur_date, cur_lines))
            cur_ver = m.group("ver")
            raw_hdr = m.group(1)
            cur_tag = raw_hdr if raw_hdr.startswith("v") else f"v{cur_ver}"
            cur_date = (m.group("date") or "").strip()
            cur_lines = []
        elif cur_ver is not None:
            cur_lines.append(line)

    if cur_ver is not None:
        raw_sections.append((cur_tag or f"v{cur_ver}", cur_ver, cur_date, cur_lines))

    entries: List[ReleaseEntry] = []
    for tag, ver, date, sec_lines in raw_sections:
        summary = ""
        body_lines: List[str] = []
        highlights: List[str] = []
        for raw in sec_lines:
            stripped = raw.strip()
            if stripped == "---":
                continue
            sm = SUMMARY_LINE_RE.match(stripped)
            if sm and not summary:
                summary = sm.group(1).strip()
                continue
            body_lines.append(raw)
            bm = TOP_BULLET_RE.match(raw)
            if bm:
                item = bm.group(1).strip().rstrip("：:")
                # Extract concise bold lead if present, otherwise trimmed bullet
                bold_match = re.match(r"^\*\*(.+?)\*\*[：:]\s*(.+)$", item)
                if bold_match:
                    lead, rest = bold_match.group(1), bold_match.group(2)
                    first_clause = re.split(r"[；;。]", rest)[0].strip()
                    if first_clause.count("`") % 2 == 1:
                        first_clause += "`"
                    highlights.append(f"**{lead}**：{first_clause}")
                else:
                    first_clause = re.split(r"[；;。]", item)[0].strip()
                    if first_clause.count("`") % 2 == 1:
                        first_clause += "`"
                    highlights.append(first_clause)

        body_md = "\n".join(body_lines).strip()
        if not summary and highlights:
            summary = "；".join(h.replace("**", "") for h in highlights[:2]) + "。"
        entries.append(
            ReleaseEntry(
                tag=tag,
                version=ver,
                date=date,
                summary=summary,
                body_markdown=body_md,
                highlights=highlights[:4],
            )
        )
    return entries


def git_lines(args: List[str]) -> List[str]:
    try:
        out = subprocess.check_output(["git", *args], stderr=subprocess.DEVNULL, text=True)
        return [l.strip() for l in out.splitlines() if l.strip()]
    except Exception:
        return []


def list_git_version_tags() -> List[str]:
    tags = git_lines(["tag", "-l", "v[0-9]*", "--sort=-v:refname"])
    return [t for t in tags if re.fullmatch(r"v\d+\.\d+\.\d+", t)]


def build_git_fallback_section(prev_tag: Optional[str], target_ref: str, repo: str) -> str:
    rev_range = f"{prev_tag}..{target_ref}" if prev_tag else f"{target_ref}~10..{target_ref}"
    rows = git_lines(["log", rev_range, "--no-merges", "--pretty=format:%h\t%s"])
    if not rows:
        rows = git_lines(["log", "-n", "5", target_ref, "--no-merges", "--pretty=format:%h\t%s"])

    feats: List[str] = []
    fixes: List[str] = []
    others: List[str] = []

    for row in rows:
        parts = row.split("\t", 1)
        if len(parts) != 2:
            continue
        sha, subj = parts
        link = f"([`{sha}`](https://github.com/{repo}/commit/{sha}))"
        lower = subj.lower()
        if lower.startswith("feat"):
            clean = re.sub(r"^feat(?:\([^)]*\))?!?:\s*", "", subj, flags=re.I)
            feats.append(f"- {clean} {link}")
        elif lower.startswith("fix"):
            clean = re.sub(r"^fix(?:\([^)]*\))?!?:\s*", "", subj, flags=re.I)
            fixes.append(f"- {clean} {link}")
        else:
            clean = re.sub(r"^[a-z]+(?:\([^)]*\))?!?:\s*", "", subj, flags=re.I)
            others.append(f"- {clean} {link}")

    blocks: List[str] = []
    if feats:
        blocks.append("### ✨ 新增功能\n" + "\n".join(feats))
    if fixes:
        blocks.append("### 🐛 问题修复\n" + "\n".join(fixes))
    if others:
        blocks.append("### 🔧 优化与工程改进\n" + "\n".join(others))
    return "\n\n".join(blocks).strip()


def parse_semver(ver: str) -> tuple[int, ...]:
    nums = re.findall(r"\d+", ver)
    return tuple(int(n) for n in nums[:3]) if nums else (0, 0, 0)


def generate_notes(
    version: str,
    tag: str,
    repo: str,
    changelog_path: pathlib.Path,
    recent_count: int = 3,
    target_ref: str = "HEAD",
) -> str:
    entries = parse_changelog(changelog_path)
    target_ver = version.lstrip("v")
    target_semver = parse_semver(target_ver)

    current_entry: Optional[ReleaseEntry] = None
    prior_entries: List[ReleaseEntry] = []

    for e in entries:
        if e.version == target_ver or e.tag == tag:
            current_entry = e
        elif parse_semver(e.version) < target_semver:
            prior_entries.append(e)

    prior_entries.sort(key=lambda e: parse_semver(e.version), reverse=True)
    recent_three = prior_entries[:recent_count]

    # Determine previous tag for compare URL & git fallback
    git_tags = list_git_version_tags()
    prev_tag: Optional[str] = recent_three[0].tag if recent_three else None
    if not prev_tag:
        for gt in git_tags:
            if parse_semver(gt.lstrip("v")) < target_semver:
                prev_tag = gt
                break

    out: List[str] = []
    date_suffix = f"（{current_entry.date}）" if (current_entry and current_entry.date) else ""
    out.append(f"## 🚀 LaoluanDesk {tag} 本次更新内容{date_suffix}")
    out.append("")

    if current_entry and current_entry.summary:
        out.append(f"> **核心变化**：{current_entry.summary}")
        out.append("")

    if current_entry and current_entry.body_markdown:
        out.append(current_entry.body_markdown)
    else:
        fallback_md = build_git_fallback_section(prev_tag, target_ref, repo)
        out.append(fallback_md or "- 常规稳定性与跨平台构建维护更新。")

    if recent_three:
        out.append("")
        out.append("---")
        out.append("")
        out.append(f"## 📋 最近 {len(recent_three)} 个版本更新简要")
        out.append("")
        for prev in recent_three:
            date_str = f"（{prev.date}）" if prev.date else ""
            rel_url = f"https://github.com/{repo}/releases/tag/{prev.tag}"
            out.append(f"### 🔹 [{prev.tag}]({rel_url}){date_str}")
            if prev.summary:
                out.append(f"- **概要**：{prev.summary}")
            for hl in prev.highlights[:3]:
                out.append(f"- {hl}")
            out.append("")

    has_ios = target_semver >= (1, 5, 11)
    platform_title = "五端安装包说明" if has_ios else "四端安装包说明"
    out.append("---")
    out.append("")
    out.append(f"## 📦 {tag} {platform_title}")
    out.append("")
    out.append(
        "纯局域网（LAN）与 Tailscale 点对点（P2P）无中心远程桌面"
        "（默认直连端口 **TCP `28118`**，自动发现端口 **UDP `28119`**）。"
    )
    out.append("")
    out.append("| 平台 | 安装包文件 | 说明 |")
    out.append("| :--- | :--- | :--- |")
    out.append(
        f"| **macOS (Apple Silicon)** | `laoluandesk-{target_ver}-macos-aarch64.dmg` | "
        "M1/M2/M3/M4 原生包（若遇系统隔离提示，执行 `xattr -cr /Applications/laoluandesk.app`） |"
    )
    out.append(
        f"| **macOS (Intel)** | `laoluandesk-{target_ver}-macos-x86_64.dmg` | Intel Mac 安装包 |"
    )
    out.append(
        f"| **Windows (x86_64)** | `laoluandesk-{target_ver}-windows-x86_64.exe` / `*-bundle.zip` | "
        "单文件安装/便携版与免安装压缩包 |"
    )
    out.append(
        f"| **Arch Linux (x86_64)** | `laoluandesk-{target_ver}-*-x86_64.pkg.tar.zst` | "
        "使用 `sudo pacman -U` 直接安装 |"
    )
    out.append(
        f"| **Android** | `laoluandesk-{target_ver}-android-arm64-v8a.apk` / `*-armeabi-v7a.apk` | "
        "已签名 APK，可直接下载安装 |"
    )
    if has_ios:
        out.append(
            f"| **iOS / iPadOS (无签名包)** | `laoluandesk-{target_ver}-ios-arm64-unsigned.ipa` | "
            "**未签名真机包（需自签名/侧载，详见下方说明）** |"
        )
        out.append("")
        out.append("> [!WARNING]")
        out.append("> ### ⚠️ iOS 无签名安装包（`*-ios-arm64-unsigned.ipa`）重要提示")
        out.append(
            "> 1. **未内置任何开发者签名凭据**：该 `.ipa` 由云端流水线通过 `--no-codesign` 无凭据构建，"
            "**无法在普通未越狱 iPhone / iPad 上直接通过 Safari 点击或隔空投送安装，需要使用者具备一定的 iOS 自签名与侧载技术能力**。"
        )
        out.append("> 2. **推荐安装方式**（已移除所有付费专属 Entitlements，兼容免费与付费签名方案）：")
        out.append(
            ">    - **个人 Apple ID 自签**：使用 **Sideloadly**、**AltStore** 或 **SideStore** "
            "登录个人 Apple ID 自签名后安装（免费 Apple ID 需按工具机制每 7 天续签一次）；"
        )
        out.append(
            ">    - **证书重签工具**：使用 **Feather**、**ESign（轻松签）** 等工具导入你自己的个人/开发者证书签名后安装；"
        )
        out.append(">    - **TrollStore（巨魔商店）**：在支持巨魔的系统版本上可直接导入免签永久安装。")
        out.append(
            "> 3. **功能范围**：受 iOS 系统沙盒限制，iOS / iPadOS 端仅作为**主控端**"
            "（完整支持局域网 `28119/udp` 自动发现与局域网 / Tailscale `28118/tcp` 点对点远控桌面及 Android 设备），不支持被远程控制。"
        )

    if prev_tag and prev_tag != tag:
        # If two tags point to the exact same commit SHA (e.g. legacy tag created without target_commitish),
        # step back to the nearest ancestor tag with a distinct commit so the GitHub compare view is non-empty.
        compare_base = prev_tag
        tag_sha = git_lines(["rev-list", "-n", "1", tag])
        base_sha = git_lines(["rev-list", "-n", "1", compare_base])
        if tag_sha and base_sha and tag_sha[0] == base_sha[0]:
            for cand in [e.tag for e in prior_entries[1:]] + git_tags:
                if parse_semver(cand.lstrip("v")) < target_semver:
                    c_sha = git_lines(["rev-list", "-n", "1", cand])
                    if not c_sha or c_sha[0] != tag_sha[0]:
                        compare_base = cand
                        break
        out.append("")
        out.append(f"**完整代码对比 (Full Changelog)**：https://github.com/{repo}/compare/{compare_base}...{tag}")

    return "\n".join(out).strip() + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate structured GitHub Release notes.")
    parser.add_argument("--version", required=True, help="App version, e.g. 1.5.18")
    parser.add_argument("--tag", default="", help="Release tag, defaults to v<version>")
    parser.add_argument("--repo", default="SteveJDK/laoluandesk", help="GitHub owner/repo")
    parser.add_argument("--changelog", default="CHANGELOG.md", help="Path to CHANGELOG.md")
    parser.add_argument("--recent-count", type=int, default=3, help="Number of prior versions to summarize")
    parser.add_argument("--target-ref", default="HEAD", help="Git ref for commit fallback")
    parser.add_argument("--output", default="", help="Write output to file path instead of stdout")
    args = parser.parse_args()

    ver = args.version.strip().lstrip("v")
    tag = args.tag.strip() or f"v{ver}"
    notes = generate_notes(
        version=ver,
        tag=tag,
        repo=args.repo,
        changelog_path=pathlib.Path(args.changelog),
        recent_count=args.recent_count,
        target_ref=args.target_ref,
    )
    if args.output:
        out_file = pathlib.Path(args.output)
        out_file.parent.mkdir(parents=True, exist_ok=True)
        out_file.write_text(notes, encoding="utf-8")
    else:
        print(notes, end="")


if __name__ == "__main__":
    main()
