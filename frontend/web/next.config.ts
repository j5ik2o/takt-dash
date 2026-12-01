import { execFileSync } from "node:child_process";
import type { NextConfig } from "next";
import { readGitBuildInfo } from "./src/state/build-info";

// ビルド元の短縮 SHA とブランチ名をビルド時に一度だけ git から取得し、env に埋め込む。
// 取得できない環境では "unknown" になり、ビルドを壊さない。
const buildInfo = readGitBuildInfo((args) =>
  execFileSync("git", args, { cwd: process.cwd(), encoding: "utf8" }),
);

const nextConfig: NextConfig = {
  // gRPC はネイティブ実装をサーバー側だけで動かす。サーバーのバンドルからは外す。
  serverExternalPackages: ["@grpc/grpc-js"],
  // アクティビティ一覧の GET だけは文書応答の Route Handler へ回す。他の画面と
  // ページ自体（app/activity/page.tsx）は App Router のままにする（issue #79）。
  async rewrites() {
    return {
      beforeFiles: [{ source: "/activity", destination: "/activity-document" }],
      afterFiles: [],
      fallback: [],
    };
  },
  env: {
    TAKTDASH_FRONTEND_COMMIT: buildInfo.commit,
    TAKTDASH_FRONTEND_BRANCH: buildInfo.branch,
  },
};

export default nextConfig;
