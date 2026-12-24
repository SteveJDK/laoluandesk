#!/usr/bin/env node
/**
 * LaoluanDesk PR Auto-Grading, Auto-Approval & Auto-Squash-Merge Engine
 *
 * Security model:
 * - Executed from the trusted base branch (`pull_request_target` sparse checkout of `.github`).
 * - Never checks out or executes untrusted code from the PR head branch.
 * - Reads `.github/pr-policy.json` solely from the base branch so PRs cannot self-escalate trust.
 * - Atomically binds `sha: auditedHeadSha` when calling GitHub's Merge API to prevent TOCTOU races.
 */

import fs from "node:fs";
import path from "node:path";

const TOKEN = process.env.GITHUB_TOKEN;
const REPO_FULL = process.env.GITHUB_REPOSITORY || "";
const EXPLICIT_PR_NUMBER = Number(process.env.PR_NUMBER || "0");
const HEAD_SHA = (process.env.HEAD_SHA || "").trim();
const POLICY_PATH = process.env.PR_POLICY_PATH || path.join(process.cwd(), ".github", "pr-policy.json");

if (!TOKEN || !REPO_FULL.includes("/") || (!EXPLICIT_PR_NUMBER && !HEAD_SHA)) {
  console.error("Missing required env: GITHUB_TOKEN, GITHUB_REPOSITORY, and (PR_NUMBER or HEAD_SHA)");
  process.exit(1);
}

const [OWNER, REPO] = REPO_FULL.split("/");
const API_BASE = `https://api.github.com/repos/${OWNER}/${REPO}`;
const COMMENT_MARKER = "<!-- laoluandesk-pr-auto-review -->";

const policy = JSON.parse(fs.readFileSync(POLICY_PATH, "utf8"));

async function ghRequest(endpoint, { method = "GET", body = undefined, allowStatus = [] } = {}) {
  const url = endpoint.startsWith("https://") ? endpoint : `${API_BASE}${endpoint}`;
  const res = await fetch(url, {
    method,
    headers: {
      Authorization: `Bearer ${TOKEN}`,
      Accept: "application/vnd.github+json",
      "X-GitHub-Api-Version": "2022-11-28",
      "User-Agent": "laoluandesk-pr-auto-review",
      ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });

  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = { raw: text };
  }

  if (!res.ok && !allowStatus.includes(res.status)) {
    throw new Error(`GitHub API ${method} ${url} failed (${res.status}): ${text}`);
  }
  return { status: res.status, ok: res.ok, data };
}

async function paginate(endpoint) {
  const items = [];
  for (let page = 1; page <= 10; page++) {
    const sep = endpoint.includes("?") ? "&" : "?";
    const { data } = await ghRequest(`${endpoint}${sep}per_page=100&page=${page}`);
    if (!Array.isArray(data) || data.length === 0) break;
    items.push(...data);
    if (data.length < 100) break;
  }
  return items;
}

function stripHtmlComments(md) {
  return (md || "")
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/- \[ \][^\n]*/g, "")
    .trim();
}

function extractAddedLines(patch) {
  if (!patch) return [];
  return patch
    .split("\n")
    .filter((line) => line.startsWith("+") && !line.startsWith("+++"))
    .map((line) => line.slice(1));
}

async function resolveTrust(pr) {
  const login = (pr.user?.login || "").trim();
  const lower = login.toLowerCase();
  const trustedList = (policy.trusted_authors || []).map((u) => String(u).toLowerCase());

  if (trustedList.includes(lower)) {
    return { trusted: true, reason: `Whitelisted team author (@${login})` };
  }

  if (policy.trust_collaborators) {
    if (["OWNER", "MEMBER", "COLLABORATOR"].includes(pr.author_association)) {
      return { trusted: true, reason: `Repository ${pr.author_association.toLowerCase()} (@${login})` };
    }
    const permRes = await ghRequest(`/collaborators/${encodeURIComponent(login)}/permission`, {
      allowStatus: [404, 403],
    });
    const perm = permRes.data?.permission;
    if (permRes.ok && ["admin", "maintain", "write"].includes(perm)) {
      return { trusted: true, reason: `Repository collaborator with ${perm} access (@${login})` };
    }
  }

  return {
    trusted: false,
    reason: `External contributor (@${login}, association: ${pr.author_association || "NONE"})`,
  };
}

function evaluatePullRequest(pr, files, commits) {
  const exemptLockfiles = new Set(policy.exempt_lockfiles_from_line_limit || []);
  const sensitivePrefixes = policy.sensitive_paths || [];

  let totalAdditions = 0;
  let totalDeletions = 0;
  let effectiveLines = 0;
  const touchedSensitive = [];
  const hardBlockers = [];
  const warnings = [];
  let touchesTests = false;
  let allDocsOrMeta = files.length > 0;
  let debugLeftovers = 0;
  let hygieneArtifacts = [];
  let largeBinaries = [];

  const secretPatterns = [
    { name: "GitHub Token", re: /\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\b/ },
    { name: "GitHub Fine-Grained PAT", re: /\bgithub_pat_[A-Za-z0-9_]{30,}\b/ },
    { name: "AWS Access Key", re: /\bAKIA[0-9A-Z]{16}\b/ },
    { name: "Private Key Block", re: /-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----/ },
  ];

  for (const file of files) {
    const filename = file.filename || "";
    const changes = (file.additions || 0) + (file.deletions || 0);
    totalAdditions += file.additions || 0;
    totalDeletions += file.deletions || 0;

    if (!exemptLockfiles.has(filename)) {
      effectiveLines += changes;
    }

    if (sensitivePrefixes.some((prefix) => filename === prefix || filename.startsWith(prefix))) {
      touchedSensitive.push(filename);
    }

    const isDocFile =
      /\.(md|txt|rst)$/i.test(filename) ||
      filename.startsWith("docs/") ||
      filename === "LICENSE";
    if (!isDocFile) {
      allDocsOrMeta = false;
    }

    if (
      /(^|\/)(tests?|__tests__)(\/|$)/i.test(filename) ||
      /_test\.(dart|rs|py|js|ts)$/i.test(filename)
    ) {
      touchesTests = true;
    }

    if (/(^|\/)(\.DS_Store|Thumbs\.db)$|\.(swp|orig|rej)$/i.test(filename)) {
      hygieneArtifacts.push(filename);
    }

    const addedLines = extractAddedLines(file.patch);
    for (const line of addedLines) {
      for (const sp of secretPatterns) {
        if (sp.re.test(line)) {
          hardBlockers.push(`Potential **${sp.name}** detected in \`${filename}\`.`);
        }
      }

      if (/^(?:<<<<<<<|>>>>>>>)\s/.test(line)) {
        hardBlockers.push(`Unresolved Git merge conflict marker in \`${filename}\`.`);
      }

      const isReviewScriptOrDoc =
        filename.startsWith(".github/") || isDocFile;
      if (!isReviewScriptOrDoc) {
        if (/rustdesk\.com/i.test(line)) {
          hardBlockers.push(
            `Central server / upstream domain \`rustdesk.com\` introduced in \`${filename}\` (violates serverless P2P redline).`
          );
        }
        if (/Java_com_laoluandesk_/i.test(line)) {
          hardBlockers.push(
            `Invalid Android JNI symbol prefix \`Java_com_laoluandesk_*\` in \`${filename}\` (JNI natives must remain \`Java_ffi_FFI_*\`).`
          );
        }
      }

      if (/\.(rs|dart)$/.test(filename)) {
        if (/#\[(?:cfg\(test\)|test)\]/.test(line)) {
          touchesTests = true;
        }
        if (/\bdbg!\s*\(/.test(line)) {
          debugLeftovers += 1;
        }
      }
    }
  }

  if (files.length === 0) {
    hardBlockers.push("Pull request contains 0 changed files.");
  }

  // Deduplicate messages
  const uniqueBlockers = [...new Set(hardBlockers)];

  // 1. Architecture & Security Score (35 pts)
  let archScore = 35;
  if (uniqueBlockers.length > 0) {
    archScore = 0;
  } else {
    if (touchedSensitive.length > 0) {
      archScore -= 10;
      warnings.push(
        `Touches CI/governance sensitive path(s): ${touchedSensitive.map((f) => `\`${f}\``).join(", ")} (requires manual merge review).`
      );
    }
    if (debugLeftovers > 0) {
      const penalty = Math.min(6, debugLeftovers * 3);
      archScore -= penalty;
      warnings.push(`Found ${debugLeftovers} \`dbg!(...)\` debug macro call(s) in added code (-${penalty} pts).`);
    }
  }
  archScore = Math.max(0, archScore);

  // 2. Scope & Modularity Score (25 pts) + Size Label
  let sizeLabel = "size/XS";
  let scopeScore = 25;
  if (effectiveLines <= 50) {
    sizeLabel = "size/XS";
    scopeScore = 25;
  } else if (effectiveLines <= 200) {
    sizeLabel = "size/S";
    scopeScore = 23;
  } else if (effectiveLines <= 500) {
    sizeLabel = "size/M";
    scopeScore = 20;
  } else if (effectiveLines <= 1200) {
    sizeLabel = "size/L";
    scopeScore = 15;
  } else {
    sizeLabel = "size/XL";
    scopeScore = 8;
    warnings.push(
      `Large effective diff (${effectiveLines} lines > ${policy.auto_merge?.max_changed_lines || 1200}); requires manual review.`
    );
  }

  const maxFiles = policy.auto_merge?.max_changed_files || 35;
  if (files.length > maxFiles) {
    scopeScore = Math.max(4, scopeScore - 4);
    warnings.push(`Touches ${files.length} files (> ${maxFiles} threshold); requires manual review.`);
  }

  // 3. PR Context & Documentation Score (15 pts)
  const title = (pr.title || "").trim();
  let titleScore = 0;
  if (/^(feat|fix|refactor|perf|docs|test|build|ci|chore|style|revert)(\([^)]+\))?!?:\s+\S+/i.test(title)) {
    titleScore = 6;
  } else if (title.length >= 8 && !/^(update|test|fix|wip)$/i.test(title)) {
    titleScore = 5;
  } else if (title.length >= 4) {
    titleScore = 2;
  }

  const cleanBody = stripHtmlComments(pr.body || "");
  let bodyScore = 0;
  if (cleanBody.length >= 80) {
    bodyScore = 9;
  } else if (cleanBody.length >= 25) {
    bodyScore = 7;
  } else if (cleanBody.length > 0) {
    bodyScore = 4;
  } else {
    warnings.push("PR description body is empty; add a brief summary & verification note for higher score.");
  }
  const contextScore = titleScore + bodyScore; // max 15

  // 4. Verification & Test Coverage Score (15 pts)
  let verifyScore = 5;
  const hasVerificationKeywords =
    /(\[x\]|tested|verified|cargo\s+test|flutter\s+test|验证|测试|编译通过|实测)/i.test(pr.body || "");
  if (allDocsOrMeta) {
    verifyScore = 15;
  } else if (touchesTests) {
    verifyScore = 15;
  } else if (hasVerificationKeywords) {
    verifyScore = 13;
  } else if (effectiveLines <= 80) {
    verifyScore = 10;
  } else {
    verifyScore = 5;
    warnings.push("No unit test additions or verification notes detected for a non-trivial code change.");
  }

  // 5. Commit & Diff Hygiene Score (10 pts)
  let hygieneScore = 10;
  if (hygieneArtifacts.length > 0) {
    hygieneScore -= 5;
    warnings.push(`Temporary/OS artifact files committed: ${hygieneArtifacts.map((f) => `\`${f}\``).join(", ")}.`);
  }
  if (commits.length > 25) {
    hygieneScore -= 2;
  }
  hygieneScore = Math.max(0, hygieneScore);

  let rawTotal = archScore + scopeScore + contextScore + verifyScore + hygieneScore;
  const hardBlocked = uniqueBlockers.length > 0;
  const totalScore = hardBlocked ? Math.min(rawTotal, 49) : rawTotal;

  let grade = "D";
  if (!hardBlocked) {
    if (totalScore >= 90) grade = "S";
    else if (totalScore >= 80) grade = "A";
    else if (totalScore >= 70) grade = "B";
    else if (totalScore >= 55) grade = "C";
    else grade = "D";
  }

  let risk = "low";
  if (
    hardBlocked ||
    touchedSensitive.length > 0 ||
    effectiveLines > (policy.auto_merge?.max_changed_lines || 1200) ||
    files.length > maxFiles
  ) {
    risk = "high";
  } else if (effectiveLines > 250 || files.length > 10) {
    risk = "medium";
  }

  return {
    totalScore,
    grade,
    risk,
    sizeLabel,
    effectiveLines,
    totalAdditions,
    totalDeletions,
    changedFiles: files.length,
    hardBlocked,
    uniqueBlockers,
    touchedSensitive,
    warnings,
    breakdown: {
      archScore,
      scopeScore,
      contextScore,
      verifyScore,
      hygieneScore,
    },
  };
}

async function syncLabels(prNumber, desiredLabels) {
  const managedPrefixes = ["grade/", "risk/", "size/"];
  const managedExact = new Set([
    "auto-approved",
    "auto-merged",
    "manual-review-required",
    "external-contributor",
  ]);

  const { data: currentLabels } = await ghRequest(`/issues/${prNumber}/labels`);
  const existingNames = (currentLabels || []).map((l) => l.name);
  const keep = existingNames.filter(
    (name) => !managedPrefixes.some((p) => name.startsWith(p)) && !managedExact.has(name)
  );
  const nextLabels = [...new Set([...keep, ...desiredLabels])];

  await ghRequest(`/issues/${prNumber}/labels`, {
    method: "PUT",
    body: { labels: nextLabels },
  });
}

async function enableGraphqlAutoMerge(nodeId) {
  const query = `
    mutation EnableAutoMerge($pullRequestId: ID!) {
      enablePullRequestAutoMerge(input: { pullRequestId: $pullRequestId, mergeMethod: SQUASH }) {
        pullRequest { number }
      }
    }
  `;
  const res = await fetch("https://api.github.com/graphql", {
    method: "POST",
    headers: {
      Authorization: `Bearer ${TOKEN}`,
      "Content-Type": "application/json",
      "User-Agent": "laoluandesk-pr-auto-review",
    },
    body: JSON.stringify({ query, variables: { pullRequestId: nodeId } }),
  });
  const json = await res.json();
  return !json.errors;
}

async function tryAutoSquashMerge(prNumber, auditedHeadSha, prTitle, prNodeId) {
  for (let attempt = 1; attempt <= 6; attempt++) {
    const { data: freshPr } = await ghRequest(`/pulls/${prNumber}`);
    if (freshPr.state !== "open") {
      return { merged: freshPr.merged === true, note: "PR is no longer open." };
    }
    if (freshPr.head?.sha !== auditedHeadSha) {
      return {
        merged: false,
        note: "Skipped auto-merge because a newer commit arrived during review; next workflow run will re-audit.",
      };
    }
    if (freshPr.mergeable === false) {
      return { merged: false, note: "PR has merge conflicts (`mergeable: false`); resolve conflicts first." };
    }
    if (freshPr.mergeable === true) {
      break;
    }
    // mergeable === null -> GitHub still computing
    await new Promise((r) => setTimeout(r, 2000));
  }

  const mergeRes = await ghRequest(`/pulls/${prNumber}/merge`, {
    method: "PUT",
    body: {
      merge_method: policy.auto_merge?.method || "squash",
      sha: auditedHeadSha,
      commit_title: `${prTitle} (#${prNumber})`,
    },
    allowStatus: [405, 409, 422],
  });

  if (mergeRes.ok && mergeRes.data?.merged) {
    return {
      merged: true,
      sha: mergeRes.data.sha,
      note: `Squash-merged into \`main\` (\`${mergeRes.data.sha.slice(0, 8)}\`).`,
    };
  }

  // Fallback: queue GitHub native auto-merge if required status checks are pending
  if (prNodeId) {
    const queued = await enableGraphqlAutoMerge(prNodeId);
    if (queued) {
      return {
        merged: false,
        queued: true,
        note: "Queued GitHub native Squash Auto-Merge (waiting for required checks to complete).",
      };
    }
  }

  return {
    merged: false,
    note: `Auto-merge deferred (${mergeRes.data?.message || `HTTP ${mergeRes.status}`}).`,
  };
}

async function reviewPullRequest(prNumber) {
  const { data: pr } = await ghRequest(`/pulls/${prNumber}`);
  if (pr.state !== "open") {
    console.log(`PR #${prNumber} is ${pr.state}; skipping.`);
    return;
  }

  const auditedHeadSha = pr.head.sha;
  const [files, commits, trust] = await Promise.all([
    paginate(`/pulls/${prNumber}/files`),
    paginate(`/pulls/${prNumber}/commits`),
    resolveTrust(pr),
  ]);

  const result = evaluatePullRequest(pr, files, commits);

  const minScore = policy.min_auto_approve_score ?? 70;
  const allowedGrades = policy.min_auto_approve_grades || ["S", "A", "B"];
  const allowedRisks = policy.auto_merge?.allow_risk_levels || ["low", "medium"];
  const defaultBranch = pr.base?.repo?.default_branch || "main";

  const manualReasons = [];
  if (pr.draft) manualReasons.push("PR is marked as **Draft**.");
  if (pr.base?.ref !== defaultBranch) {
    manualReasons.push(`Target branch is \`${pr.base?.ref}\` instead of \`${defaultBranch}\`.`);
  }
  if (!trust.trusted) {
    manualReasons.push(
      `Author is not yet a repository collaborator or in \`.github/pr-policy.json\` (\`trusted_authors\`).`
    );
  }
  if (result.hardBlocked) {
    manualReasons.push("One or more architecture/security redlines failed.");
  }
  if (result.touchedSensitive.length > 0) {
    manualReasons.push("Modified sensitive CI workflow or PR governance files.");
  }
  if (result.totalScore < minScore || !allowedGrades.includes(result.grade)) {
    manualReasons.push(
      `Grade **${result.grade}** (${result.totalScore}/100) is below auto-approval threshold (${minScore}+ / ${allowedGrades.join("/")}).`
    );
  }
  if (!allowedRisks.includes(result.risk)) {
    manualReasons.push(`Risk level \`${result.risk}\` requires manual maintainer confirmation.`);
  }

  const canAutoApprove = manualReasons.length === 0;

  const labels = [`grade/${result.grade}`, `risk/${result.risk}`, result.sizeLabel];
  if (!trust.trusted) labels.push("external-contributor");
  if (canAutoApprove) labels.push("auto-approved");
  else labels.push("manual-review-required");

  const gradeEmoji = {
    S: "🏆",
    A: "🟢",
    B: "🔵",
    C: "🟠",
    D: "🔴",
  }[result.grade];

  const verdictLine = canAutoApprove
    ? "✅ **Auto-Approved** — Meets team trust, quality grade, and serverless P2P safety gates."
    : result.hardBlocked
      ? "🛑 **Changes Requested** — Redline check failed; auto-approval blocked."
      : "👀 **Manual Review Required** — Graded automatically; awaiting maintainer confirmation.";

  const lines = [
    COMMENT_MARKER,
    `## ${gradeEmoji} LaoluanDesk PR Auto-Review: **Grade ${result.grade}** (\`${result.totalScore}/100\`)`,
    "",
    verdictLine,
    "",
    "| Metric | Result |",
    "| :--- | :--- |",
    `| **Audited Commit** | \`${auditedHeadSha.slice(0, 8)}\` |`,
    `| **Grade & Score** | **${result.grade}** (\`${result.totalScore} / 100\`) |`,
    `| **Risk & Size** | \`risk/${result.risk}\` · \`${result.sizeLabel}\` (\`+${result.totalAdditions} / -${result.totalDeletions}\` across ${result.changedFiles} file(s), effective \`${result.effectiveLines}\` lines) |`,
    `| **Author Trust** | ${trust.trusted ? "✅ Trusted" : "🔒 External"} — ${trust.reason} |`,
    "",
    "### 📊 5-Dimension Scorecard",
    "",
    "| Dimension | Score | Max |",
    "| :--- | :---: | :---: |",
    `| Architecture & Security Redlines | \`${result.breakdown.archScore}\` | 35 |`,
    `| Blast Radius & Modularity | \`${result.breakdown.scopeScore}\` | 25 |`,
    `| PR Context & Description | \`${result.breakdown.contextScore}\` | 15 |`,
    `| Verification & Test Signal | \`${result.breakdown.verifyScore}\` | 15 |`,
    `| Commit & Diff Hygiene | \`${result.breakdown.hygieneScore}\` | 10 |`,
  ];

  if (result.uniqueBlockers.length > 0) {
    lines.push("", "### 🛑 Blocking Redlines", ...result.uniqueBlockers.map((b) => `- ${b}`));
  }

  if (result.warnings.length > 0) {
    lines.push("", "### 💡 Notes & Suggestions", ...result.warnings.map((w) => `- ${w}`));
  }

  if (!canAutoApprove && manualReasons.length > 0) {
    lines.push("", "### 🔍 Why Auto-Approval Was Not Triggered", ...manualReasons.map((r) => `- ${r}`));
  }

  let reviewEvent = "COMMENT";
  if (pr.user?.login !== "github-actions[bot]") {
    if (canAutoApprove) reviewEvent = "APPROVE";
    else if (result.hardBlocked) reviewEvent = "REQUEST_CHANGES";
  }

  await syncLabels(prNumber, labels);

  await ghRequest(`/pulls/${prNumber}/reviews`, {
    method: "POST",
    body: {
      commit_id: auditedHeadSha,
      event: reviewEvent,
      body: lines.join("\n"),
    },
  });

  console.log(
    `Submitted ${reviewEvent} review for PR #${prNumber}: Grade ${result.grade} (${result.totalScore}/100)`
  );

  if (canAutoApprove && policy.auto_merge?.enabled) {
    const mergeOutcome = await tryAutoSquashMerge(prNumber, auditedHeadSha, pr.title, pr.node_id);
    console.log("Auto-merge outcome:", mergeOutcome);

    if (mergeOutcome.merged) {
      await syncLabels(prNumber, [...labels, "auto-merged"]);
    } else if (mergeOutcome.note) {
      await ghRequest(`/issues/${prNumber}/comments`, {
        method: "POST",
        body: `${COMMENT_MARKER}\nℹ️ **Auto-Merge Status**: ${mergeOutcome.note}`,
      });
    }
  }
}

async function main() {
  if (EXPLICIT_PR_NUMBER > 0) {
    await reviewPullRequest(EXPLICIT_PR_NUMBER);
    return;
  }

  const openPrs = await paginate("/pulls?state=open");
  const matched = openPrs.filter((p) => p.head?.sha === HEAD_SHA);
  if (matched.length === 0) {
    console.log(`No open pull requests found matching HEAD_SHA=${HEAD_SHA}.`);
    return;
  }

  for (const p of matched) {
    await reviewPullRequest(p.number);
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
