// #483：状態の配信の接続が終わった理由の行（console.info の 1 行）を取り込む。
//
// 行の形（本番の実装が満たす形）:
//   [taktDash][watch] reason=<理由> screen=<画面の識別子> attempt=<番号> [code=<gRPC の状態の番号>]
//
// - reason=upstream_end    backend の WatchState が終わった
// - reason=upstream_error  backend の WatchState がエラーで終わった（code を付ける。期限超過も含む）
// - reason=client_gone     受け手が去った（要求の abort、本文の cancel）
// - reason=superseded      同じ画面の新しい試行の接続に付け替えた
// - reason=send_failed     受け手への送信（符号化と列への追加）が失敗した
//
// screen と attempt は route を通る接続で確かめる。
import assert from "node:assert/strict";

const PREFIX = "[taktDash][watch] ";

export type WatchLog = {
  lines: string[];
  restore: () => void;
};

export const captureWatchLog = (): WatchLog => {
  const original = console.info;
  const lines: string[] = [];
  console.info = (...data: unknown[]) => {
    const line = data.map(String).join(" ");
    if (line.startsWith(PREFIX)) {
      lines.push(line);
      return;
    }
    original(...data);
  };
  return {
    lines,
    restore: () => {
      console.info = original;
    },
  };
};

export const watchLogField = (line: string, key: string): string | undefined =>
  line
    .split(" ")
    .find((part) => part.startsWith(`${key}=`))
    ?.slice(key.length + 1);

/** 行がちょうど 1 本で理由が `reason` であることを確かめて、その行を返す。 */
export const assertOneWatchLine = (lines: string[], reason: string): string => {
  assert.equal(lines.length, 1, `終わりの理由の行はちょうど 1 本（${reason}）: ${JSON.stringify(lines)}`);
  const line = lines[0]!;
  assert.equal(watchLogField(line, "reason"), reason, line);
  assert.ok(!line.includes("\n"), `1 行で出す: ${JSON.stringify(line)}`);
  return line;
};
