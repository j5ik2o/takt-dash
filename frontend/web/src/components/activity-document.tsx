// アクティビティ一覧の文書（HTML のみ）を描くための外枠と文書組み立て。
// App Router の layout は全ページで概要の状態（判断待ちの本文を含む）を
// クライアント部品へ渡すため、文書応答では使わず、表示に必要な値だけを
// サイドバーへ渡す。スタイルは本番ビルドの成果物から活動ページ向けの
// CSS を指す（Route Handler は layout を経由しないため）。
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import type { ReactElement, ReactNode } from "react";
import type { DashboardState } from "../proto/taktdash";
import { serverHref } from "../state/anchors";
import { commitsDiffer, normalizeBuildInfo } from "../state/build-info";
import {
  notRespondingProjectText,
  notRespondingProjects,
  serverDisplayState,
  serverStateLabel,
} from "../state/dashboard";
import { toRunCount } from "../state/domain-primitives";
import { formatClock } from "../state/format";
import { readCountText, readCoverage } from "../state/read-coverage";
import { dashboardStateFromProto } from "../state/restore-state";
import { isCurrentPath } from "./sidebar";

const PAGES = [
  { href: "/", label: "概要" },
  { href: "/decisions", label: "判断待ち" },
  { href: "/projects", label: "プロジェクト" },
  { href: "/goals", label: "ゴール" },
  { href: "/activity", label: "アクティビティ" },
  { href: "/conversations", label: "会話" },
] as const;

const FRONTEND_BUILD = normalizeBuildInfo({
  commit: process.env.TAKTDASH_FRONTEND_COMMIT,
  branch: process.env.TAKTDASH_FRONTEND_BRANCH,
});

// サイドバーの表示値を Sidebar と同じ規則で組み立てる。文書の静的描画では
// next/link のクライアント部品を描けないため、リンクは通常のアンカーで出す。
// 表示に使う値（サーバー状態・件数・下端の注記）は共通の関数で決める。
export function ActivityDocumentShell({
  state,
  snapshotLoaded,
  currentPath,
  children,
}: {
  state: DashboardState;
  snapshotLoaded: boolean;
  currentPath: string;
  children: ReactNode;
}): ReactElement {
  const restored = dashboardStateFromProto(state);
  const servers = restored.servers;
  const projects = restored.projects;
  const pendingCount = restored.pendingDecisions.length;
  const backendBuild = normalizeBuildInfo(restored.buildInfo);
  const readableServers = servers.filter((server) => !server.writeOnly);
  const connectedCount = readableServers.filter((server) => server.connected).length;
  const notResponding = notRespondingProjects(projects);
  const footerContent = (
    <>
      <p>最終読み取り時刻 {restored.readAt ? formatClock(restored.readAt) : "不明"}</p>
      <p>
        {snapshotLoaded
          ? `${readableServers.length}台中${connectedCount}台から読めています`
          : "サーバーの総数・接続台数は不明です。"}
      </p>
      {notResponding.map((project) => (
        <p className="stale-note" key={`${project.serverId}:${project.name}`}>
          {notRespondingProjectText(project)}
        </p>
      ))}
      <p style={{ overflowWrap: "anywhere" }}>
        frontend {FRONTEND_BUILD.commit} ({FRONTEND_BUILD.branch})
      </p>
      <p style={{ overflowWrap: "anywhere" }}>
        backend {backendBuild.commit} ({backendBuild.branch})
      </p>
      {commitsDiffer(FRONTEND_BUILD, backendBuild) ? <p>コミットが不一致です</p> : null}
    </>
  );
  return (
    <div className="shell">
      <nav className="sidebar" aria-label="画面と集約対象のサーバー">
        {/* 文書の静的描画では next/link を描けないため、通常のアンカーにする。 */}
        {/* eslint-disable-next-line @next/next/no-html-link-for-pages */}
        <a className="brand" href="/">
          taktDash
        </a>
        <div className="side-block">
          <p className="side-title">サーバー</p>
          <ul className="srv-list">
            {servers.map((server) => {
              const runCount = toRunCount(
                restored.runs.filter((run) => run.serverId === server.serverId).length,
              );
              const displayState = serverDisplayState(server, runCount, projects);
              const ownProjects = projects.filter((project) => project.serverId === server.serverId);
              const countText =
                ownProjects.length === 0
                  ? "対象なし"
                  : readCountText(runCount, readCoverage(ownProjects));
              return (
                <li key={server.serverId}>
                  <span className={`dot ${displayState}`} aria-hidden="true" />
                  <a className="nm" href={serverHref(server.serverId)}>
                    {server.name}
                  </a>
                  <span className="cnt">run {countText}</span>
                  <span className="srv-state">{serverStateLabel(displayState)}</span>
                </li>
              );
            })}
          </ul>
        </div>
        <div className="side-block">
          <p className="side-title">ページ</p>
          <ul className="nav">
            {PAGES.map((page) => {
              const current = isCurrentPath(currentPath, page.href);
              return (
                <li key={page.href}>
                  <a
                    href={page.href}
                    className={current ? "on" : undefined}
                    aria-current={current ? "page" : undefined}
                  >
                    {page.label}
                  </a>
                  {page.href === "/decisions" && pendingCount > 0 ? (
                    <span className="badge">{pendingCount}件</span>
                  ) : null}
                </li>
              );
            })}
          </ul>
        </div>
        <div className="side-foot">{footerContent}</div>
        <details className="side-foot">
          <summary>詳細</summary>
          {footerContent}
        </details>
      </nav>
      <div className="content">{children}</div>
    </div>
  );
}

let cachedCssHrefs: string[] | undefined;

export function activityDocumentCssHrefs(): string[] {
  if (cachedCssHrefs !== undefined) {
    return cachedCssHrefs;
  }
  const nextDir = join(process.cwd(), ".next");
  let hrefs: string[] = [];
  try {
    const manifest = JSON.parse(readFileSync(join(nextDir, "app-build-manifest.json"), "utf8")) as {
      pages?: Record<string, string[]>;
    };
    const files = manifest.pages?.["/activity/page"] ?? [];
    hrefs = files.filter((file) => file.endsWith(".css")).map((file) => `/_next/${file}`);
  } catch {
    hrefs = [];
  }
  if (hrefs.length === 0) {
    // Turbopack の成果物は static/chunks 配下へ CSS を置く。ページ別 manifest に
    // CSS が載らないため、static 配下の CSS をすべて指す（通常は全体で1つ）。
    try {
      hrefs = readdirSync(join(nextDir, "static"), { recursive: true })
        .map((file) => String(file).replaceAll("\\", "/"))
        .filter((file) => file.endsWith(".css"))
        .sort()
        .map((file) => `/_next/static/${file}`);
    } catch {
      hrefs = [];
    }
  }
  cachedCssHrefs = hrefs;
  return hrefs;
}

const escapeHtml = (value: string): string =>
  value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;");

/** 完全な HTML 文書として描く。JavaScript なしで読めることを前提にする。
 * react-dom/server は静的 import だと Turbopack の部品グラフ検査に触れるため、
 * 描画の直前に動的 import で読み込む。 */
export async function renderActivityDocument(title: string, body: ReactNode, script?: string): Promise<string> {
  const { renderToStaticMarkup } = await import("react-dom/server");
  const markup = renderToStaticMarkup(<>{body}</>);
  const css = activityDocumentCssHrefs()
    .map((href) => `<link rel="stylesheet" href="${escapeHtml(href)}">`)
    .join("");
  const scriptTag = script === undefined ? "" : `<script>${script}</script>`;
  return (
    `<!DOCTYPE html><html lang="ja"><head><meta charset="utf-8">` +
    `<meta name="viewport" content="width=device-width, initial-scale=1">` +
    `<title>${escapeHtml(title)}</title>${css}</head><body>${markup}${scriptTag}</body></html>`
  );
}
