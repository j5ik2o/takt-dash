// issue #40 の PR 1b：BFF が読む更新間隔の選択肢と `refresh_ms` の解析（設計 D5・E1・P1）。
//
// 選択肢は生成物の RefreshRate から作り、数値を TypeScript に書き写さない。既定の選択は名前で
// 1 か所に置く。`refresh_ms` は 4 つの選択肢のどれかだけを要求として読み、それ以外はすべて
// 要求なし（REFRESH_RATE_UNSPECIFIED）にして、ストリームを止めない。
//
// 保存値の検証（parseStoredRefreshRate）・文言（refreshRateLabel）・readLag は PR 3 の分なので、
// ここでは書かない。
//
// まだ無いモジュールを名前つきで import するとファイル全体が読み込みで落ちるため、
// テストごとに動的 import で読み、テストごとに落ちるようにする。
import test from "node:test";
import assert from "node:assert/strict";
import { RefreshRate } from "../../src/proto/taktdash.ts";
import { STATE_STREAM_STALE_TIMEOUT_MS } from "../../src/components/state-stream.ts";

type RefreshRateModule = {
  REFRESH_RATE_OPTIONS: readonly RefreshRate[];
  DEFAULT_REFRESH_RATE: RefreshRate;
  parseRefreshRateParam: (params: URLSearchParams) => RefreshRate;
};

const loadRefreshRate = async (): Promise<RefreshRateModule> =>
  (await import("../../src/state/refresh-rate.ts")) as unknown as RefreshRateModule;

const CHOICES = [
  RefreshRate.REFRESH_RATE_ONE_SECOND,
  RefreshRate.REFRESH_RATE_TWO_SECONDS,
  RefreshRate.REFRESH_RATE_FIVE_SECONDS,
  RefreshRate.REFRESH_RATE_TEN_SECONDS,
];

test("選択肢は RefreshRate の 4 つを短い順に持ち、UNSPECIFIED と UNRECOGNIZED は入らない（E1）", async () => {
  const { REFRESH_RATE_OPTIONS } = await loadRefreshRate();
  assert.deepEqual([...REFRESH_RATE_OPTIONS], CHOICES);
  assert.deepEqual([...REFRESH_RATE_OPTIONS], [1000, 2000, 5000, 10000]);
  assert.equal(REFRESH_RATE_OPTIONS.includes(RefreshRate.REFRESH_RATE_UNSPECIFIED), false);
  assert.equal(REFRESH_RATE_OPTIONS.includes(RefreshRate.UNRECOGNIZED), false);
});

test("既定の選択は 1 秒（名前で置く）（E1）", async () => {
  const { DEFAULT_REFRESH_RATE } = await loadRefreshRate();
  assert.equal(DEFAULT_REFRESH_RATE, RefreshRate.REFRESH_RATE_ONE_SECOND);
  assert.equal(DEFAULT_REFRESH_RATE, 1000);
});

test("画面の見張り 40 秒は、backend の要求の寿命の上限 max(3 × 最大の選択肢, 15 秒) より長い（E1）", async () => {
  // backend の TTL_FACTOR（3）と TTL_MIN（15 秒）は TS から読めないので、同じ式をここにも 1 本持つ
  // （設計の「数値の置き場所」）。
  const { REFRESH_RATE_OPTIONS } = await loadRefreshRate();
  const longestTtlMs = Math.max(3 * Math.max(...REFRESH_RATE_OPTIONS), 15_000);
  assert.equal(longestTtlMs, 30_000);
  assert.equal(STATE_STREAM_STALE_TIMEOUT_MS, 40_000);
  assert.ok(STATE_STREAM_STALE_TIMEOUT_MS > longestTtlMs);
});

test("refresh_ms の 4 つの選択肢は、そのままの値で要求になる（E23）", async () => {
  const { parseRefreshRateParam } = await loadRefreshRate();
  for (const rate of CHOICES) {
    assert.equal(parseRefreshRateParam(new URLSearchParams(`refresh_ms=${rate}`)), rate);
    assert.equal(
      parseRefreshRateParam(new URLSearchParams(`screen=0123456789abcdef0123456789abcdef&attempt=1&refresh_ms=${rate}`)),
      rate,
      "ほかの引数と並んでいても読む",
    );
  }
});

test("選択肢でない refresh_ms は、どれも要求なし（REFRESH_RATE_UNSPECIFIED）になる（E23・壊しうる入力）", async () => {
  const { parseRefreshRateParam } = await loadRefreshRate();
  const cases = [
    "",
    "refresh_ms",
    "refresh_ms=",
    "refresh_ms=0",
    "refresh_ms=999",
    "refresh_ms=1001",
    "refresh_ms=10001",
    "refresh_ms=15000",
    "refresh_ms=1e3",
    "refresh_ms=1000.0",
    "refresh_ms=1000.5",
    "refresh_ms=-1000",
    "refresh_ms=+1000",
    "refresh_ms=01000",
    "refresh_ms=0x3e8",
    "refresh_ms=%201000",
    "refresh_ms=1000%20",
    "refresh_ms=abc",
    "refresh_ms=NaN",
    "refresh_ms=Infinity",
    "refresh_ms=%EF%BC%91%EF%BC%90%EF%BC%90%EF%BC%90", // 全角の「１０００」
    "refresh_ms=REFRESH_RATE_ONE_SECOND",
    "refresh_ms=1000&refresh_ms=1000",
    "refresh_ms=1000&refresh_ms=2000",
    "REFRESH_MS=1000",
  ];
  for (const query of cases) {
    assert.equal(
      parseRefreshRateParam(new URLSearchParams(query)),
      RefreshRate.REFRESH_RATE_UNSPECIFIED,
      `${JSON.stringify(query)} は要求なし`,
    );
  }
});

const mulberry32 = (seed: number): (() => number) => {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
};

const PIECES = [
  "",
  "0",
  "1",
  "5",
  "9",
  "00",
  "000",
  "1000",
  "2000",
  "5000",
  "10000",
  "-",
  "+",
  ".",
  "e",
  "x",
  " ",
  "%",
  "&",
  "=",
  "refresh_ms",
  "１",
  "\u0000",
  "￿",
  "🙂",
];

test("どんな問い合わせ文字列でも parseRefreshRateParam は例外を投げず、4 つのどれかか UNSPECIFIED を返す（P1）", async () => {
  const { parseRefreshRateParam } = await loadRefreshRate();
  const allowed = new Set<number>([RefreshRate.REFRESH_RATE_UNSPECIFIED, ...CHOICES]);
  for (let seed = 1; seed <= 500; seed += 1) {
    const rand = mulberry32(0x40 * 1000 + seed);
    const pick = () => PIECES[Math.floor(rand() * PIECES.length)]!;
    const values: string[] = [];
    const count = Math.floor(rand() * 4);
    for (let index = 0; index < count; index += 1) {
      const length = Math.floor(rand() * 4);
      values.push(Array.from({ length }, pick).join(""));
    }
    const params = new URLSearchParams();
    for (const value of values) {
      params.append("refresh_ms", value);
    }
    if (rand() < 0.5) {
      params.append("screen", "0123456789abcdef0123456789abcdef");
      params.append("attempt", String(Math.floor(rand() * 10)));
    }
    let parsed: RefreshRate;
    try {
      parsed = parseRefreshRateParam(params);
    } catch (error) {
      assert.fail(`seed=${seed} ${params.toString()} で例外: ${String(error)}`);
    }
    assert.ok(allowed.has(parsed), `seed=${seed} ${params.toString()} → ${parsed}`);
    // 4 つのどれかになるのは、refresh_ms がちょうど 1 つで、その文字列が選択肢の 10 進表記のときだけ。
    const expected =
      values.length === 1 && CHOICES.some((rate) => String(rate) === values[0])
        ? Number(values[0])
        : RefreshRate.REFRESH_RATE_UNSPECIFIED;
    assert.equal(parsed, expected, `seed=${seed} ${params.toString()}`);
  }
});
