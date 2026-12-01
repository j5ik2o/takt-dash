// Playwright 用に、製品の部品とインライン CSS をそのまま含む HTML を出す。
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { WorkflowProgressCard } from "../../src/components/workflow-progress-card.tsx";
import {
  classifyWorkflow,
  projectCard,
  type WorkflowNode,
} from "../../src/state/workflow-progress.ts";

const identity = { definitionId: "browser-workflow", version: "v1" };
const scope = { runId: "local/project/run", callPath: [] };
const detailHref = "/runs/run%2F%E7%A2%BA%E8%AA%8D%20%237";
const longName = `prepare_change_${"unbroken_workflow_identifier_".repeat(26)}final`;

function step(id: string, name: string, next: string): WorkflowNode {
  return { id, name, kind: "agent", rules: [{ next, ruleIndex: 0 }] };
}

export type RenderedCard = {
  html: string;
  description: string;
  sections: string[];
  longName: string;
  detailHref: string;
};

function render(
  nodes: readonly WorkflowNode[],
  currentStepId: string,
  complete: boolean,
): RenderedCard {
  const layout = classifyWorkflow({
    ...identity,
    startId: "1",
    nodes,
    singleLevel: true,
    complete,
  });
  const projection = projectCard({
    ...layout,
    stepNamesById: Object.fromEntries(nodes.map(({ id, name }) => [id, name])),
  }, {
    card: { ...scope, runStatus: "running" },
    snapshot: {
      ...scope,
      ...identity,
      current: { stepId: currentStepId, execution: 3 },
      counts: { complete: true, byStepId: { [currentStepId]: 3 } },
    },
  });
  const html = renderToStaticMarkup(createElement(WorkflowProgressCard, { projection, detailHref }));
  return {
    html,
    description: projection.description,
    sections: projection.sections.map(({ description }) => description),
    longName,
    detailHref,
  };
}

const stages = Array.from({ length: 18 }, (_, index) => step(
  String(index + 1),
  index === 6 ? longName : `ワークフロー段階 ${index + 1} の正式名`,
  index === 17 ? "COMPLETE" : String(index + 2),
));

process.stdout.write(JSON.stringify({
  normal: render(stages, "7", true),
  fallback: render([step("2", "定義先頭の確認", "COMPLETE"), step("1", longName, "2")], "1", false),
}));
