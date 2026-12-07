import type { ReactElement } from "react";
import Link from "next/link";

// backend は run の記録が残っていない run を NOT_FOUND で返し、RunDetailLoader が
// notFound() でこの画面へ回す（issue #570）。
export default function RunNotFound(): ReactElement {
  return (
    <main className="page">
      <h1>run の記録が残っていません</h1>
      <p>終わった run の記録は、worktree の削除と一緒に消えることがあります。</p>
      <Link href="/">概要に戻る</Link>
    </main>
  );
}
