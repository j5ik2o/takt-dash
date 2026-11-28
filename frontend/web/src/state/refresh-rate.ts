// issue #40 の PR 1b：画面が選ぶ更新間隔の選択肢と、BFF が読む `refresh_ms` の解析。
//
// 選択肢は生成物の RefreshRate から作り、数値をここへ書き写さない。既定の選択は名前で
// 1 か所に置く。`refresh_ms` は、ちょうど 1 つだけあり、その文字列が選択肢の 10 進の
// 正規表記と一致するときだけ要求として読む。それ以外（01000・+1000・1000.0・前後の
// 空白・全角・繰り返しなど）はすべて要求なしにする。壊れた URL で気づかれずに
// 1 秒の要求にならないためである（設計 D5・E23）。
import { RefreshRate } from "../proto/taktdash";

/** 画面が選べる更新間隔。短い順。UNSPECIFIED と UNRECOGNIZED は入らない。 */
export const REFRESH_RATE_OPTIONS: readonly RefreshRate[] = [
  RefreshRate.REFRESH_RATE_ONE_SECOND,
  RefreshRate.REFRESH_RATE_TWO_SECONDS,
  RefreshRate.REFRESH_RATE_FIVE_SECONDS,
  RefreshRate.REFRESH_RATE_TEN_SECONDS,
];

/** 保存値が無いときの既定の選択は 1 秒。 */
export const DEFAULT_REFRESH_RATE: RefreshRate = RefreshRate.REFRESH_RATE_ONE_SECOND;

/**
 * URL の `refresh_ms` を要求として読む。選択肢でない値はすべて
 * REFRESH_RATE_UNSPECIFIED（要求なし）を返し、例外を投げない。
 */
export function parseRefreshRateParam(params: URLSearchParams): RefreshRate {
  const values = params.getAll("refresh_ms");
  if (values.length !== 1) {
    return RefreshRate.REFRESH_RATE_UNSPECIFIED;
  }
  const value = values[0];
  for (const rate of REFRESH_RATE_OPTIONS) {
    if (String(rate) === value) {
      return rate;
    }
  }
  return RefreshRate.REFRESH_RATE_UNSPECIFIED;
}
