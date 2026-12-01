// アクティビティ一覧の文書応答。/activity への GET は next.config の
// rewrite でここへ届く。通常画面は App Router のままにし、この URL だけを
// 文書として返すことで、概要状態（判断待ちの本文を含む）を埋め込まずに
// 全行を HTML へ描く。閲覧範囲は Rust 発行者の権威ファイルと要求の 2 点で照合し、
// 確認できなければ行・候補・控えを一切開示しない（#79 A1）。
import { readActivityAuthority, renderAuthorityUnavailable } from "@/src/server/activity-authority";
import { renderActivityPage } from "@/src/server/activity-document-page";

export const dynamic = "force-dynamic";

export async function GET(request: Request): Promise<Response> {
  const url = new URL(request.url);
  const authority = readActivityAuthority();
  if (authority === undefined) {
    return renderAuthorityUnavailable(url.searchParams);
  }
  return renderActivityPage(authority, url.searchParams, new Date());
}
