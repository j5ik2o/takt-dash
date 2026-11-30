// run 詳細のログの追記分を、画面の状態へ適用する。
//
// 初期表示は RSC が GetRunDetail から得た log_tail の行です。開いている間は Route Handler
// （/api/runs/[slug]/updates）から追記分を取り、reset なら行を置き換え、そうでなければ末尾へ足す。
// 続きの位置（世代と最後の行の番号）は、backend が返した値だけから作る。
//
// 生成コード（src/proto/taktdash.ts）の fromJSON は @grpc/grpc-js を値として読み込むため、
// ブラウザ側のバンドルへ持ち込めない。応答の JSON はここで復元する。

import { formatClock } from "./format";

/** 画面が保持する行の上限。backend が番号付きで保持する行の上限と同じです。 */
export const MAX_RUN_LOG_LINES = 200;

/** 応答1回分に含まれる記録の大きさの合計の上限。backend の窓のバイト上限と同じです。 */
export const MAX_RUN_LOG_WIRE_BYTES = 508 * 1024;

/** 記録1件の大きさ（包みを含む）の上限。backend の1件の上限と同じです。 */
export const MAX_RECORD_WIRE_BYTES = 16 * 1024;

/** 前回受け取った行の位置。 */
export type RunLogCursor = {
  epoch: number;
  sequence: number;
};

/** 画面に出す1行。番号は backend から届いた行だけが持つ。大きさは v1 の行だけが
 * 持ち、保持する窓の累積の上限を数えるために使います。 */
export type RunLogLineView = {
  sequence?: number;
  text: string;
  wireSize?: number;
};

/** v1 の記録1件（issue #80 A1）。 */
export type RunRecordView = {
  sequence: number;
  source: string;
  kind: string;
  step: string;
  recordedAt: Date | undefined;
  timeApproximate: boolean;
  json: string;
  truncated: boolean;
  wireSize: number;
};

/** セッションログからの活動の印。 */
export type RunSessionActivityView = {
  latestTool: string | undefined;
  toolUseCount: number;
  updatedAt: Date | undefined;
};

/** run 詳細のログの節の状態。 */
export type RunLogView = {
  lines: readonly RunLogLineView[];
  // 位置を持たない間は、次の取得で全体を受け取る。
  cursor: RunLogCursor | undefined;
  activity: RunSessionActivityView | undefined;
  logsRemoved: boolean;
  // v1 の状態（issue #80 A1）。v0 の間は持たない。
  recordVersion?: number;
  // 確定した窓に入っている全記録の番号と大きさ（表示しない付随・セッションの
  // 記録も含みます）。窓の上限（200件・508 KiB）は表示行だけでなく全記録で
  // 数えるため、行とは別に持ちます。
  recordWindow?: readonly { sequence: number; wireSize: number }[];
  lastSuccessAt?: Date;
  tailUnconfirmed?: boolean;
  historyOmitted?: boolean;
  // 未知の版への応答を受けたため、次の取得だけ位置なしの v0 で問い合わせる。
  versionProbe?: boolean;
  // 未知の版が v0 の問い合わせでも続いたため、版非対応として自動取得を止める。
  unsupportedVersion?: boolean;
  // v1 で確定した位置への v0 の応答を受けたため、v0 への切替を保留している。
  // 確定した版（recordVersion）は v1 のままで、表示・活動・鮮度も v1 のものを
  // 保ちます。次の取得は位置なしの v0 で、その reset が届いて初めて v0 を
  // 確定します。
  versionSwitchPending?: boolean;
  // v0 で確定した後、上流が v1 へ戻っていないかを位置なしの v1 で探る印。
  // 印が立った取得だけ、取得側が位置を持たずに v1 で問い合わせます。確定した
  // 位置と表示は保ち、探索の応答（旧版の reset や通信失敗）は表示へ混ぜません。
  v1Probe?: boolean;
  // v0 で確定した表示への v1 の応答を受けたため、v1 への切替を待っている。
  // 確定した版（recordVersion）は v0 のままで、表示・活動・鮮度も v0 のものを
  // 保ちます。次の取得は位置なしの v1 で、その reset が届いて初めて v1 を
  // 確定します。末尾未確認と差分では確定しません。
  v1SwitchPending?: boolean;
  // v0 で確定してから v1 の探りを出すまでの、v0 の取得の回数。
  v0Polls?: number;
};

/** v0 で確定した後、この回数の取得ごとに1回、位置なしの v1 で探りを出す。 */
const V1_PROBE_EVERY_POLLS = 30;

/** 次の取得で要求する記録の版。v1 の探りと v1 への切替待ちは 1、未知版の探りと
 * v0 への切替保留と v0 で確定した後は 0、それ以外は 1 です。 */
export function runLogRequestVersion(view: RunLogView): number {
  if (view.v1Probe === true || view.v1SwitchPending === true) {
    return 1;
  }
  if (view.versionProbe === true || view.versionSwitchPending === true || view.recordVersion === 0) {
    return 0;
  }
  return 1;
}

/** Route Handler から届いた追記分。 */
export type RunUpdates = {
  epoch: number;
  reset: boolean;
  lines: readonly { sequence: number; text: string }[];
  activity: RunSessionActivityView;
  logsRemoved: boolean;
  // v1 の項目（issue #80 A1）。v0 の応答には現れない。
  recordVersion?: number;
  records?: readonly RunRecordView[];
  oldestSequence?: number;
  nextSequence?: number;
  historyOmitted?: boolean;
  lastSuccessAt?: Date;
  tailUnconfirmed?: boolean;
};

export function initialRunLogView(logTail: string, logsRemoved: boolean): RunLogView {
  return {
    lines: logTail === "" ? [] : logTail.split("\n").map((text) => ({ text })),
    cursor: undefined,
    activity: undefined,
    logsRemoved,
  };
}

/** 追記分を適用した新しい状態を返す。元の状態は変えない。 */
export function applyRunUpdates(view: RunLogView, updates: RunUpdates): RunLogView {
  const version = updates.recordVersion;
  if (version !== undefined && version !== 0 && version !== 1) {
    // 未知の版。応答の中身は取り込まず、位置なしの v0 で一度だけ問い合わせます。
    // v0 でも未知の版が続いたら、確認済みの表示を保って版非対応にします。
    if (updates.logsRemoved) {
      return { ...view, lines: [], cursor: undefined, logsRemoved: true, tailUnconfirmed: false };
    }
    if (view.versionProbe === true) {
      return { ...view, versionProbe: false, unsupportedVersion: true };
    }
    return { ...view, cursor: undefined, versionProbe: true, logsRemoved: updates.logsRemoved };
  }
  if (version === 1) {
    return applyRecordUpdates(view, updates);
  }
  // v0 の応答（版の項目が無い応答を含みます）。
  if (view.recordVersion === 1 && view.cursor !== undefined) {
    // 確定した v1 の位置へ宛てた応答で版が変わったため、この応答では v0 を
    // 確定しません。位置だけを落として切替を保留し、確定した版と、表示・
    // 活動・鮮度・省略注記は v1 のものを保ちます。logsRemoved だけは先に
    // 適用します。次の位置なしの v0 の reset が届いて初めて v0 を確定します。
    if (updates.logsRemoved) {
      return { ...view, lines: [], cursor: undefined, logsRemoved: true, tailUnconfirmed: false, versionSwitchPending: true };
    }
    return { ...view, cursor: undefined, versionSwitchPending: true };
  }
  if (view.versionSwitchPending === true) {
    // v0 への切替待ちでは、正規の reset だけが v0 を確定します。空の差分を含む
    // 差分では、版・活動・鮮度を確定しません。logsRemoved だけは他の項目より
    // 先に採用し、確定した版と活動と鮮度は保ちます。
    if (updates.logsRemoved) {
      return { ...view, lines: [], cursor: undefined, logsRemoved: true };
    }
    if (!updates.reset) {
      return view;
    }
  }
  if (!updates.reset && view.cursor === undefined && updates.lines.length > 0) {
    // 行を持つ位置のない差分は、どの表示にも足しません。正規の reset を
    // 待ちます（行を持たない応答は、活動の印と logsRemoved だけを差し替える
    // 従来の経路で扱います）。
    // v1 の探りを出していた場合は探りを解き、次の取得は位置なしの v0 にします。
    if (view.v1Probe === true) {
      return { ...view, v1Probe: false };
    }
    return view;
  }
  const merged = updates.reset ? updates.lines : [...view.lines, ...updates.lines];
  const last = updates.lines.at(-1);
  let cursor: RunLogCursor | undefined;
  if (last !== undefined) {
    cursor = { epoch: updates.epoch, sequence: last.sequence };
  } else if (!updates.reset) {
    cursor = view.cursor;
  }
  const confirmed: RunLogView = {
    ...view,
    lines: merged.slice(Math.max(0, merged.length - MAX_RUN_LOG_LINES)),
    cursor,
    activity: updates.activity,
    logsRemoved: updates.logsRemoved,
    recordVersion: 0,
    versionProbe: false,
    versionSwitchPending: false,
    v1SwitchPending: false,
    v1Probe: false,
    // v0 の確定で、v1 の末尾未確認と成功時刻は消します。
    lastSuccessAt: undefined,
    tailUnconfirmed: false,
    historyOmitted: updates.historyOmitted ?? (updates.reset ? false : view.historyOmitted),
  };
  // v0 で確定した後は、一定回数の取得ごとに位置なしの v1 で探りを出し、
  // 上流が v1 へ戻ったときに再交渉できるようにします。探りの間も確定した
  // 位置は保ち、取得側がその取得だけ位置を持たずに問い合わせます。
  const polls = (view.v0Polls ?? 0) + 1;
  if (polls >= V1_PROBE_EVERY_POLLS) {
    return { ...confirmed, v1Probe: true, v0Polls: 0 };
  }
  return { ...confirmed, v0Polls: polls };
}

/** 応答を確定できなかったため、確認済みの表示と省略注記を保ったまま位置なしで取り直す。 */
function refetchWithoutCursor(view: RunLogView, updates: RunUpdates): RunLogView {
  return { ...view, cursor: undefined, activity: updates.activity };
}

/**
 * v1 の記録を、ログの行の文字列にする（issue #80 A1）。
 *
 * 用途の見分けは proto の record source に基づきます。ローカル本体（body）は従来形式
 * （ISO時刻＋分類＋step）の1行だけを描画し、構造化した JSON は出しません。遠隔
 * （remote）の記録時刻は従来どおり時計形式です。付随・セッション（session）と
 * 出所が分からない記録は、推定でログへ昇格させず、行にしません。公開項目が欠けて
 * いれば、原文や未保証の内容で補わず、欠けた項目を省いた固定の形にします。
 */
function recordLineText(record: RunRecordView): string | undefined {
  if (record.source !== "body" && record.source !== "remote") {
    return undefined;
  }
  const time =
    record.recordedAt === undefined
      ? ""
      : record.source === "remote"
        ? formatClock(record.recordedAt)
        : record.recordedAt.toISOString();
  const kind = record.kind === "" ? "記録" : record.kind;
  return [time, kind, record.step].filter((part) => part !== "").join(" ");
}

/** 世代・番号・大きさとして採用できる、安全な非負整数かどうか。 */
const isSafeCount = (value: number): boolean => Number.isSafeInteger(value) && value >= 0;

/** 検査を通った v1 の記録の並びと、表示行への変換結果。 */
type PreparedRecords = {
  records: readonly RunRecordView[];
  sequences: readonly number[];
  lines: RunLogLineView[];
};

/** v1 の記録の並びを検査し、表示行へ変換する。欠番や重複がある並び、世代・番号・
 * 大きさが安全な非負整数でない応答、件数や大きさの上限を超える応答は採用できない
 * ため undefined を返します。 */
function prepareRecords(updates: RunUpdates): PreparedRecords | undefined {
  const records = updates.records ?? [];
  const sequences = records.map((record) => record.sequence);
  const consecutive = sequences.every((sequence, index) => index === 0 || sequence === sequences[index - 1] + 1);
  const countsValid =
    isSafeCount(updates.epoch) &&
    (updates.oldestSequence === undefined || isSafeCount(updates.oldestSequence)) &&
    (updates.nextSequence === undefined || isSafeCount(updates.nextSequence)) &&
    records.every(
      (record) =>
        Number.isSafeInteger(record.sequence) &&
        record.sequence >= 1 &&
        Number.isSafeInteger(record.wireSize) &&
        record.wireSize >= 1 &&
        record.wireSize <= MAX_RECORD_WIRE_BYTES,
    );
  const wireBytes = records.reduce((sum, record) => sum + record.wireSize, 0);
  if (!consecutive || !countsValid || records.length > MAX_RUN_LOG_LINES || wireBytes > MAX_RUN_LOG_WIRE_BYTES) {
    return undefined;
  }
  const lines: RunLogLineView[] = [];
  for (const record of records) {
    const text = recordLineText(record);
    if (text !== undefined) {
      lines.push({ sequence: record.sequence, text, wireSize: record.wireSize });
    }
  }
  return { records, sequences, lines };
}

/** v1（記録の窓）の追記分を適用する。行・位置・省略注記は、応答が確定できたときに
 * 一括で置き換えます。検査を通らない応答は捨てて位置なしで取り直します。
 * 末尾未確認の間は確認済みの行と位置を保ちます。 */
function applyRecordUpdates(view: RunLogView, updates: RunUpdates): RunLogView {
  if (view.recordVersion === 0 && view.v1SwitchPending !== true) {
    // v0 で確定した表示への v1 の応答は、版が合わないため採用しません。活動と
    // 鮮度も v0 のものを保ちます。logsRemoved だけは先に扱います。確定した版は
    // v0 のまま、位置だけを落として v1 への切替待ちにし、次の取得は位置なしの
    // v1 にします（上流が v1 へ戻った場合の再交渉）。
    return {
      ...view,
      lines: updates.logsRemoved ? [] : view.lines,
      cursor: undefined,
      logsRemoved: updates.logsRemoved,
      v1SwitchPending: true,
      v1Probe: false,
      v0Polls: undefined,
    };
  }
  const waitingForV1 = view.recordVersion === 0;
  if (waitingForV1 && updates.logsRemoved) {
    // 切替待ちでも logsRemoved だけは先に採用し、確定した版と活動は保ちます。
    return { ...view, lines: [], cursor: undefined, logsRemoved: true };
  }
  if (updates.logsRemoved) {
    return {
      ...view,
      lines: [],
      cursor: undefined,
      activity: updates.activity,
      logsRemoved: true,
      recordVersion: 1,
      tailUnconfirmed: false,
      versionProbe: false,
      versionSwitchPending: false,
      v1SwitchPending: false,
      v1Probe: false,
    };
  }
  if (updates.tailUnconfirmed === true) {
    if (waitingForV1) {
      // 切替待ちでは末尾未確認で版・活動・鮮度を確定しません。
      return view;
    }
    return {
      ...view,
      activity: updates.activity,
      logsRemoved: updates.logsRemoved,
      recordVersion: 1,
      tailUnconfirmed: true,
      versionProbe: false,
      versionSwitchPending: false,
    };
  }
  const prepared = prepareRecords(updates);
  if (prepared === undefined) {
    if (waitingForV1) {
      return view;
    }
    return refetchWithoutCursor(view, updates);
  }
  if (updates.reset) {
    return applyRecordReset(view, updates, prepared);
  }
  if (waitingForV1) {
    // 切替待ちでは差分で v1 を確定しません。正規の reset を待ちます。
    return view;
  }
  return applyRecordDiff(view, updates, prepared);
}

/** v1 の reset を適用する。非空の reset は最古と末尾の両方を持ち、件数がその範囲と
 * 一致しなければ採用しません。空の reset は末尾が0（または省略）で最古が1（または
 * 省略）のときだけ確定し、食い違うなら表示と省略注記を保って位置なしで取り直します。 */
function applyRecordReset(view: RunLogView, updates: RunUpdates, prepared: PreparedRecords): RunLogView {
  const { records, sequences } = prepared;
  if (records.length > 0) {
    if (updates.oldestSequence === undefined || updates.nextSequence === undefined) {
      return refetchWithoutCursor(view, updates);
    }
    if (sequences[0] !== updates.oldestSequence || sequences.at(-1) !== updates.nextSequence) {
      return refetchWithoutCursor(view, updates);
    }
    if (records.length !== updates.nextSequence - updates.oldestSequence + 1) {
      return refetchWithoutCursor(view, updates);
    }
  } else if (updates.nextSequence !== undefined && updates.nextSequence !== 0) {
    return refetchWithoutCursor(view, updates);
  } else if (updates.oldestSequence !== undefined && updates.oldestSequence !== 1) {
    // 空窓の最古は1です。食い違う最古を持つ空の reset は確定しません。
    return refetchWithoutCursor(view, updates);
  }
  // 空の reset では省略された nextSequence を 0 として、新しい世代の空窓を確定します。
  const next = updates.nextSequence ?? sequences.at(-1) ?? 0;
  return {
    ...view,
    lines: prepared.lines,
    recordWindow: records.map((record) => ({ sequence: record.sequence, wireSize: record.wireSize })),
    cursor: { epoch: updates.epoch, sequence: next },
    activity: updates.activity,
    logsRemoved: updates.logsRemoved,
    recordVersion: 1,
    lastSuccessAt: updates.lastSuccessAt ?? view.lastSuccessAt,
    tailUnconfirmed: false,
    historyOmitted: updates.historyOmitted ?? false,
    versionProbe: false,
    versionSwitchPending: false,
    v1SwitchPending: false,
    v1Probe: false,
  };
}

/** v1 の差分を適用する。位置を飛ばす差分と、次の位置が無い・最後の記録と合わない
 * 非空の差分は採用しません。保持位置が上流の最古より前（最古−1 より前）を指す
 * 差分は、続きが欠けるため確定せず位置なしで取り直します。足した結果も、全記録
 * （表示しない記録も含みます）で数えた件数と累積の大きさの上限へ先頭から落として
 * 連続した末尾へ絞り、画面の行はその確定した窓から選びます。落とした場合は省略
 * 注記を立てます。上流の最古が進んでも、確認済みの行は上限の絞り以外では
 * 落としません。 */
function applyRecordDiff(view: RunLogView, updates: RunUpdates, prepared: PreparedRecords): RunLogView {
  const { records, sequences } = prepared;
  const cursor = view.cursor;
  if (cursor === undefined || cursor.epoch !== updates.epoch) {
    return refetchWithoutCursor(view, updates);
  }
  if (updates.oldestSequence !== undefined && cursor.sequence < updates.oldestSequence - 1) {
    return refetchWithoutCursor(view, updates);
  }
  if (records.length > 0) {
    if (sequences[0] !== cursor.sequence + 1) {
      return refetchWithoutCursor(view, updates);
    }
    // 非空の差分は次の位置を必ず持ち、最後の記録と一致しなければ採用しません。
    if (updates.nextSequence === undefined || sequences.at(-1) !== updates.nextSequence) {
      return refetchWithoutCursor(view, updates);
    }
  } else if (updates.nextSequence !== undefined && updates.nextSequence !== cursor.sequence) {
    // 空の差分は位置を進めません。次の位置が省略された場合は現在の位置を保ちます。
    return refetchWithoutCursor(view, updates);
  }
  const next = updates.nextSequence ?? cursor.sequence;
  // 窓の算定は全記録で行います。窓の保持が無い状態（復元した表示など）では、
  // 表示行の番号と大きさから窓を組み直します。
  const previousWindow =
    view.recordWindow ??
    view.lines.flatMap((line) =>
      line.sequence === undefined ? [] : [{ sequence: line.sequence, wireSize: line.wireSize ?? 0 }],
    );
  let window = [...previousWindow, ...records.map((record) => ({ sequence: record.sequence, wireSize: record.wireSize }))];
  let windowBytes = window.reduce((sum, entry) => sum + entry.wireSize, 0);
  let dropped = false;
  while (window.length > MAX_RUN_LOG_LINES || windowBytes > MAX_RUN_LOG_WIRE_BYTES) {
    const head = window[0];
    if (head === undefined) {
      break;
    }
    windowBytes -= head.wireSize;
    window = window.slice(1);
    dropped = true;
  }
  const windowStart = window[0]?.sequence;
  const lines = [...view.lines, ...prepared.lines].filter(
    (line) => line.sequence === undefined || windowStart === undefined || line.sequence >= windowStart,
  );
  return {
    ...view,
    lines,
    recordWindow: window,
    cursor: { epoch: updates.epoch, sequence: next },
    activity: updates.activity,
    logsRemoved: updates.logsRemoved,
    recordVersion: 1,
    lastSuccessAt: updates.lastSuccessAt ?? view.lastSuccessAt,
    tailUnconfirmed: false,
    historyOmitted: dropped || (updates.historyOmitted ?? view.historyOmitted),
    versionProbe: false,
    versionSwitchPending: false,
    v1SwitchPending: false,
    v1Probe: false,
  };
}

/** 追記分を返す Route Handler の URL。位置が無ければ問い合わせを付けない。 */
export function runUpdatesUrl(runSlug: string, cursor: RunLogCursor | undefined): string {
  const base = `/api/runs/${encodeURIComponent(runSlug)}/updates`;
  if (cursor === undefined) {
    return base;
  }
  const params = new URLSearchParams({ epoch: String(cursor.epoch), after: String(cursor.sequence) });
  return `${base}?${params.toString()}`;
}

export { degradeUnguaranteedUpdates, restoreRunUpdates } from "./run-log-restore";
