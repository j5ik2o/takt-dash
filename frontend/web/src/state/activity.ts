import type { ActivityEvent } from "../proto/taktdash";
import { ACTIVITY_KIND } from "./proto-values";

// 通知の本文の改行の表れ方。元の文面では、改行が「\n」という文字の並び
// （エスケープされた形）で入っている場合と、実際の改行で入っている場合がある。
// どちらの形も改行として扱い、それ以外の文字列はそのまま残す。
const BODY_LINE_BREAK = /\\r\\n|\\n|\r\n|\r|\n/;

// 通知の本文を行に分ける。改行の生の「\n」と実際の改行のどちらも行の区切りになる。
export function activityBodyLines(body: string): string[] {
  return body.split(BODY_LINE_BREAK);
}

// 接続状態の変化を表す出来事。件数と期間を1行にまとめる対象です。
const isConnectionKind = (kind: number): boolean =>
  kind === ACTIVITY_KIND.CONNECTION_LOST || kind === ACTIVITY_KIND.CONNECTION_RESTORED;

export type ActivityGroup = {
  events: ActivityEvent[];
  count: number;
  newest: ActivityEvent;
  oldest: ActivityEvent;
};

// backend が返す最新順の配列を受け取り、隣接する同一サーバー・同一プロジェクト・同一種別の
// 接続イベントだけを1つのまとまりにします。切断と復帰は種別が違うためまとめません。
// 非接続の出来事は1件ずつのまとまりとして返します。
export function groupActivityEvents(events: readonly ActivityEvent[]): ActivityGroup[] {
  const groups: ActivityGroup[] = [];
  for (const event of events) {
    const current = groups.at(-1);
    const canMerge =
      current !== undefined &&
      current.events.length > 0 &&
      isConnectionKind(event.kind) &&
      event.kind === current.events[0]!.kind &&
      event.serverId === current.events[0]!.serverId &&
      event.project !== undefined &&
      event.project === current.events[0]!.project;
    if (canMerge) {
      current.events.push(event);
      current.count = current.events.length;
      current.oldest = event;
      continue;
    }
    groups.push({ events: [event], count: 1, newest: event, oldest: event });
  }
  return groups;
}

// 絞り込み・種類の固定名・要約は、#79 の一覧文書からも使う。

export type ActivityFilter = {
  kind?: string[];
  project?: string[];
  server?: string[];
};

const dedupeValues = (value: string | string[] | undefined): string[] | undefined => {
  if (value === undefined) {
    return undefined;
  }
  const values = Array.isArray(value) ? value : [value];
  return [...new Set(values)];
};

// URL の検索パラメーターから絞り込みを作る。未知のキーは無視し、重複は1つにまとめる。
// server の空文字は空サーバーの明示として捨てない。
export function activityFilterFromQuery(
  query: Record<string, string | string[] | undefined>,
): ActivityFilter {
  const filter: ActivityFilter = {};
  const kind = dedupeValues(query.kind);
  if (kind !== undefined) {
    filter.kind = kind;
  }
  const project = dedupeValues(query.project);
  if (project !== undefined) {
    filter.project = project;
  }
  const server = dedupeValues(query.server);
  if (server !== undefined) {
    filter.server = server;
  }
  return filter;
}

export const hasActivityFilter = (filter: ActivityFilter | undefined): boolean =>
  filter !== undefined &&
  (filter.kind !== undefined || filter.project !== undefined || filter.server !== undefined);

// 種類の列挙値に対応した固定名。未定義・未認識の種類は "other" にまとめる。
export function activityKindSlug(kind: number): string {
  switch (kind) {
    case ACTIVITY_KIND.GOAL_CREATED:
      return "goal_created";
    case ACTIVITY_KIND.RUN_STARTED:
      return "run_started";
    case ACTIVITY_KIND.TASK_COMPLETED:
      return "task_completed";
    case ACTIVITY_KIND.INQUIRY:
      return "inquiry";
    case ACTIVITY_KIND.AWAITING_MERGE:
      return "awaiting_merge";
    case ACTIVITY_KIND.PAUSED:
      return "paused";
    case ACTIVITY_KIND.BLOCKED:
      return "blocked";
    case ACTIVITY_KIND.CONNECTION_LOST:
      return "connection_lost";
    case ACTIVITY_KIND.CONNECTION_RESTORED:
      return "connection_restored";
    case ACTIVITY_KIND.TASK_FAILED:
      return "task_failed";
    case ACTIVITY_KIND.TASK_EXCEEDED:
      return "task_exceeded";
    case ACTIVITY_KIND.TASK_PR_FAILED:
      return "task_pr_failed";
    case ACTIVITY_KIND.RUN_FAILED:
      return "run_failed";
    case ACTIVITY_KIND.RUN_ABORTED:
      return "run_aborted";
    case ACTIVITY_KIND.BACKEND_STARTED:
      return "backend_started";
    default:
      return "other";
  }
}

export const KNOWN_ACTIVITY_KINDS: readonly number[] = [
  ACTIVITY_KIND.GOAL_CREATED,
  ACTIVITY_KIND.RUN_STARTED,
  ACTIVITY_KIND.TASK_COMPLETED,
  ACTIVITY_KIND.INQUIRY,
  ACTIVITY_KIND.AWAITING_MERGE,
  ACTIVITY_KIND.PAUSED,
  ACTIVITY_KIND.BLOCKED,
  ACTIVITY_KIND.CONNECTION_LOST,
  ACTIVITY_KIND.CONNECTION_RESTORED,
  ACTIVITY_KIND.TASK_FAILED,
  ACTIVITY_KIND.TASK_EXCEEDED,
  ACTIVITY_KIND.TASK_PR_FAILED,
  ACTIVITY_KIND.RUN_FAILED,
  ACTIVITY_KIND.RUN_ABORTED,
  ACTIVITY_KIND.BACKEND_STARTED,
];

const SUMMARY_MAX_GRAPHEMES = 32;
const SUMMARY_MAX_BYTES = 96;
const ELLIPSIS = "…";
const ELLIPSIS_BYTES = 3;

const textEncoder = new TextEncoder();
const byteLength = (text: string): number => textEncoder.encode(text).length;

type SegmenterLike = { segment: (text: string) => Iterable<{ segment: string }> };
type SegmenterCtor = new (locale: string, opts: { granularity: string }) => SegmenterLike;
const graphemeSegmenter: SegmenterLike | undefined = (() => {
  const ctor = Reflect.get(Intl, "Segmenter") as SegmenterCtor | undefined;
  return ctor === undefined ? undefined : new ctor("ja", { granularity: "grapheme" });
})();

const graphemesOf = (text: string): string[] => {
  if (graphemeSegmenter !== undefined) {
    return [...graphemeSegmenter.segment(text)].map((part) => part.segment);
  }
  return Array.from(text);
};

const SENTENCE_END = /[。？！?!]/;

// 行の要約。空行を飛ばした先頭行の最初の一文を取り、既知の定型文は外枠を外す。
// 省略記号込みで最大32書記素・96バイトに収め、続きがある場合や上限を超える場合は
// 末尾に省略記号を1つだけ付ける。
export function activitySummary(body: string, kind: number): string {
  // 定型文は、行に分ける前に本文全体と照合して外枠を外す。引用の中に改行
  // （実際の改行とエスケープされた改行のどちらでも）が入っていても、本文全体が
  // 種類に対応する完全な定型に一致する場合だけ外す。一致しない本文はそのまま
  // 通常の要約規則へ渡す。
  const wrapper =
    kind === ACTIVITY_KIND.INQUIRY
      ? /^問い合わせ「([\s\S]+)」を受け付けました。$/.exec(body)
      : kind === ACTIVITY_KIND.GOAL_CREATED
        ? /^ゴール「([\s\S]+)」が登録されました。$/.exec(body)
        : null;
  const source = wrapper !== null ? wrapper[1]! : body;
  const lines = activityBodyLines(source).filter((line) => line.trim() !== "");
  if (lines.length === 0) {
    return "";
  }
  const content = lines[0]!;
  let hasMore = lines.length > 1;
  const end = SENTENCE_END.exec(content);
  let sentence = content;
  if (end !== null && end.index < content.length - 1) {
    sentence = content.slice(0, end.index + 1);
    hasMore = true;
  }
  if (sentence.endsWith(ELLIPSIS)) {
    sentence = sentence.replace(/…+$/, "");
    hasMore = true;
  }
  const fits = (text: string): boolean =>
    graphemesOf(text).length <= SUMMARY_MAX_GRAPHEMES && byteLength(text) <= SUMMARY_MAX_BYTES;
  if (!hasMore && fits(sentence)) {
    return sentence;
  }
  let prefix = "";
  let count = 0;
  let bytes = 0;
  for (const grapheme of graphemesOf(sentence)) {
    const graphemeBytes = byteLength(grapheme);
    if (count + 2 > SUMMARY_MAX_GRAPHEMES || bytes + graphemeBytes + ELLIPSIS_BYTES > SUMMARY_MAX_BYTES) {
      break;
    }
    prefix += grapheme;
    count += 1;
    bytes += graphemeBytes;
  }
  return `${prefix}${ELLIPSIS}`;
}

// 候補の選択値（pid）と表示用の略称。pid は正式名の正確な UTF-8 列へ版と用途を
// 付けて決める決定的な値で、表示順や略称からは作らない。同じ名前は再取得や
// 並べ替えの後でも同じ pid になり、異なる名前が同じ pid になる場合は候補を
// 作る側で検出して失敗させる（snapshot 構築側の責務）。
const HASH_ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz";

function hashText(input: string): string {
  // tsconfig の target が ES2017 のため、BigInt リテラルではなく BigInt() で作る。
  const mask = BigInt("0xffffffffffffffff");
  const prime = BigInt("0x100000001b3");
  let hash = BigInt("0xcbf29ce484222325");
  for (const byte of new TextEncoder().encode(input)) {
    hash ^= BigInt(byte);
    hash = (hash * prime) & mask;
  }
  hash = ((hash ^ (hash >> BigInt(30))) * BigInt("0xbf58476d1ce4e5b9")) & mask;
  hash = ((hash ^ (hash >> BigInt(27))) * BigInt("0x94d049bb133111eb")) & mask;
  hash = hash ^ (hash >> BigInt(31));
  let out = "";
  for (let i = 0; i < 13; i += 1) {
    out += HASH_ALPHABET[Number(hash & BigInt(31))];
    hash >>= BigInt(5);
  }
  return out;
}

/** プロジェクトの正式名から安定した選択値を作る。 */
export function projectPid(name: string): string {
  return `p${hashText(`taktdash:project-pid:v1:${name}`)}`;
}

const DISPLAY_NAME_MAX_BYTES = 24;

// 識別符号込みで24バイトまでの略称。収まる名前はそのまま返す。符号は対象を
// 特定する値から決めるため、同じ対象はどのスナップショットでも同じ略称になる。
export function displayAbbreviation(value: string, code: string): string {
  if (byteLength(value) <= DISPLAY_NAME_MAX_BYTES) {
    return value;
  }
  const suffix = `…${code}`;
  const budget = DISPLAY_NAME_MAX_BYTES - byteLength(suffix);
  let prefix = "";
  let bytes = 0;
  for (const grapheme of graphemesOf(value)) {
    const graphemeBytes = byteLength(grapheme);
    if (bytes + graphemeBytes > budget) {
      break;
    }
    prefix += grapheme;
    bytes += graphemeBytes;
  }
  return `${prefix}${suffix}`;
}

/** 行と候補で使うプロジェクトの表示名（長名だけ略称）。 */
export function projectDisplayName(name: string): string {
  return displayAbbreviation(name, hashText(`taktdash:project-pid:v1:${name}`).slice(0, 4));
}

/** 行で使うサーバーの表示名（長名だけ略称）。 */
export function serverDisplayName(serverId: string, name: string): string {
  return displayAbbreviation(name, hashText(`taktdash:server-name:v1:${serverId}`).slice(0, 4));
}
