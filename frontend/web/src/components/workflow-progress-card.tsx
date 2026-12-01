// 概要カードに workflow の進行を表示する専用部品（issue #280）。
//
// 入力は投影済みの CardProjection だけであり、順番と正式名、状態と回数は
// 投影の説明文をそのまま読み順どおりに出す。色だけに情報を置かず、
// 状態の記号と文字を区画ごとに併記する。接続線は主経路の辺がある場合だけ
// 印を付けた要素として描き、線種は投影が確認した線種だけを付け、証拠が
// ない辺には線種を付けない。線なしの縮退と照合できない表示では描かない。
// 詳細リンクは、渡された符号化済みの href を再構成せずそのまま使う。
// 区画列と長い名前は折り返し、画面幅や名前の長さで順序を変えたり
// 横スクロールを作ったりしない。

import type { CSSProperties, ReactElement } from "react";
import type { CardProjection } from "../state/workflow-progress";

export type WorkflowProgressCardProps = Readonly<{
  projection: CardProjection;
  /** 概要の既存リンクと重複させないときは省略する。 */
  detailHref?: string;
}>;

const rootStyle: CSSProperties = {
  boxSizing: "border-box",
  maxWidth: "100%",
  overflowWrap: "anywhere",
};

const sectionListStyle: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "0.25rem 0.75rem",
  margin: 0,
  paddingLeft: "1.25rem",
  maxWidth: "100%",
  boxSizing: "border-box",
};

const sectionStyle: CSSProperties = {
  flex: "1 1 8rem",
  minWidth: 0,
  maxWidth: "100%",
  overflowWrap: "anywhere",
  wordBreak: "break-word",
};

const connectorRowStyle: CSSProperties = {
  display: "flex",
  gap: "0.25rem",
  maxWidth: "100%",
};

const connectorStyle: CSSProperties = {
  flex: "1 1 0",
  minWidth: 0,
};

export function WorkflowProgressCard({
  projection,
  detailHref,
}: WorkflowProgressCardProps): ReactElement {
  const hasSections = projection.sections.length > 0;
  return (
    <div style={rootStyle}>
      <p style={rootStyle}>{projection.description}</p>
      {projection.branches
        .filter((branch) => branch.totalCount !== undefined)
        .map((branch) => (
          <p key={`${branch.from}-${branch.to}`} style={rootStyle}>
            {branch.description}
          </p>
        ))}
      {hasSections && projection.edges.length > 0 ? (
        <div aria-hidden="true" style={connectorRowStyle}>
          {projection.edges.map((edge) => (
            <span
              key={`${edge.from}-${edge.to}-${edge.ruleIndex}`}
              data-workflow-edge={edge.ruleIndex}
              data-from={edge.from}
              data-to={edge.to}
              style={
                edge.lineStyle === undefined
                  ? connectorStyle
                  : { ...connectorStyle, borderTop: `2px ${edge.lineStyle} currentColor` }
              }
            />
          ))}
        </div>
      ) : null}
      {hasSections ? (
        <ol style={sectionListStyle}>
          {projection.sections.map((section) => (
            <li key={section.stepId} style={sectionStyle}>
              {section.description}
            </li>
          ))}
        </ol>
      ) : null}
      {detailHref !== undefined && detailHref !== "" ? (
        <p>
          <a href={detailHref}>run の詳細を見る</a>
        </p>
      ) : null}
    </div>
  );
}
