// specs/quint/decision-offline-actions/offlineActions.qnt（fixed）の --mbt トレースを
// frontend/web/src/components/decision-actions.tsx（DecisionActions）と
// decision-actions-view.tsx / confirm-dialog.tsx / state/decision-actions.ts へリプレイする Quint MBT。
import test, { mock } from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import { defineDriver, run, stateCheck } from "@firfi/quint-connect";
import { DecisionActions } from "../src/components/decision-actions.tsx";
import { PendingDecisionType, type PendingDecision } from "../src/proto/taktdash.ts";
import { createActionableDashboardState, NOW } from "../test/support/fixtures.ts";

const SPEC_PATH = path.resolve(
  import.meta.dirname,
  "../../../specs/quint/decision-offline-actions/offlineActions.qnt",
);
const DEFAULT_QUINT_BIN = path.resolve(
  import.meta.dirname,
  "../../../node_modules/.bin/quint",
);

const CONFIRM_ACCEPT_DELAY_MS = 500;
const SEED = "0x450";
const N_TRACES = 100;
const MAX_STEPS = 30;

const MODEL_ACTIONS = [
  "disconnect",
  "reconnect",
  "focusTrigger",
  "focusElsewhere",
  "open",
  "focusInDialog",
  "confirm",
  "cancel",
  "settle",
] as const;

type SpecKind = "Merge" | "Registration" | "Report";
type SpecFocus = "Trigger" | "Heading" | "Confirm" | "Cancel" | "Link" | "Elsewhere" | "Body";
type DialogFocus = "Heading" | "Confirm" | "Cancel" | "Link";
type SpecSent = { connected: boolean; open: number };

const SPEC_KINDS: ReadonlySet<SpecKind> = new Set(["Merge", "Registration", "Report"]);
const DIALOG_FOCUSES: ReadonlySet<DialogFocus> = new Set(["Heading", "Confirm", "Cancel", "Link"]);

const itfTag = <T extends string>(
  allowed: ReadonlySet<T>,
): {
  readonly "~standard": {
    readonly version: 1;
    readonly vendor: string;
    readonly validate: (
      value: unknown,
    ) => { readonly value: T } | { readonly issues: ReadonlyArray<{ readonly message: string }> };
    readonly types?: { readonly input: unknown; readonly output: T };
  };
} => ({
  "~standard": {
    version: 1,
    vendor: "takt-dash-mbt",
    validate(value: unknown) {
      const tag =
        typeof value === "string"
          ? value
          : typeof value === "object" && value !== null && "tag" in value && typeof value.tag === "string"
            ? value.tag
            : undefined;
      if (tag !== undefined && allowed.has(tag as T)) {
        return { value: tag as T };
      }
      return { issues: [{ message: `Unexpected ITF variant: ${JSON.stringify(value)}` }] };
    },
  },
});

const itfKind = itfTag(SPEC_KINDS);
const itfDialogFocus = itfTag(DIALOG_FOCUSES);

let domInstalled = false;
const installDomEnvironment = (): void => {
  if (domInstalled) {
    return;
  }
  domInstalled = true;
  const dom = new JSDOM("<!doctype html><html><body></body></html>", { url: "http://localhost/" });
  const scope = globalThis as unknown as Record<string, unknown>;
  const win = dom.window as unknown as Record<string, unknown>;
  for (const key of Object.getOwnPropertyNames(dom.window)) {
    if (key in scope) {
      continue;
    }
    try {
      scope[key] = win[key];
    } catch {
      // 読み出せないプロパティはマウントに不要として飛ばす。
    }
  }
  for (const [key, value] of [
    ["window", dom.window],
    ["document", dom.window.document],
    ["navigator", dom.window.navigator],
  ] as const) {
    Object.defineProperty(scope, key, { value, configurable: true, writable: true });
  }
  scope.IS_REACT_ACT_ENVIRONMENT = true;
};

const decisions = createActionableDashboardState().pendingDecisions;

const decisionFixture = (kind: SpecKind): { decision: PendingDecision; triggerLabel: string } => {
  switch (kind) {
    case "Merge": {
      const found = decisions.find(
        (decision) => decision.type === PendingDecisionType.PENDING_DECISION_TYPE_AWAITING_MERGE,
      );
      assert.ok(found !== undefined, "フィクスチャにマージ待ちがある");
      return { decision: found, triggerLabel: "マージする" };
    }
    case "Registration": {
      const found = decisions.find(
        (decision) =>
          decision.type === PendingDecisionType.PENDING_DECISION_TYPE_GOAL_REGISTRATION && decision.revision === 7,
      );
      assert.ok(found !== undefined, "フィクスチャにゴール登録待ちがある");
      return { decision: found, triggerLabel: "ゴール登録を承認する" };
    }
    case "Report": {
      const found = decisions.find((decision) => decision.inquiryId === "inquiry-operation");
      assert.ok(found !== undefined, "フィクスチャに作業の依頼がある");
      return { decision: found, triggerLabel: "実施した" };
    }
  }
};

type ProjectedState = {
  kind: SpecKind;
  connected: boolean;
  busy: boolean;
  dialog: boolean;
  focus: SpecFocus;
  opens: number;
  confirms: number;
  openedWhileDisconnected: boolean;
  stolen: boolean;
  sent: SpecSent[];
};

const extractSpecState = (raw: unknown): ProjectedState => {
  const rec = raw as Record<string, unknown>;
  const prefix = "fixed::offlineActions::";
  const kindObj = rec[`${prefix}kind`] as { tag: SpecKind };
  const focusObj = rec[`${prefix}focus`] as { tag: SpecFocus };
  const rawSent = rec[`${prefix}sent`] as Array<{ connected: boolean; open: bigint | number }>;
  return {
    kind: kindObj.tag,
    connected: Boolean(rec[`${prefix}connected`]),
    busy: Boolean(rec[`${prefix}busy`]),
    dialog: Boolean(rec[`${prefix}dialog`]),
    focus: focusObj.tag,
    opens: Number(rec[`${prefix}opens`]),
    confirms: Number(rec[`${prefix}confirms`]),
    openedWhileDisconnected: Boolean(rec[`${prefix}openedWhileDisconnected`]),
    stolen: Boolean(rec[`${prefix}stolen`]),
    sent: rawSent.map((item) => ({
      connected: Boolean(item.connected),
      open: Number(item.open),
    })),
  };
};

const statesEqual = (spec: ProjectedState, impl: ProjectedState): boolean =>
  spec.kind === impl.kind &&
  spec.connected === impl.connected &&
  spec.busy === impl.busy &&
  spec.dialog === impl.dialog &&
  spec.focus === impl.focus &&
  spec.opens === impl.opens &&
  spec.confirms === impl.confirms &&
  spec.openedWhileDisconnected === impl.openedWhileDisconnected &&
  spec.stolen === impl.stolen &&
  spec.sent.length === impl.sent.length &&
  spec.sent.every(
    (entry, index) =>
      entry.connected === impl.sent[index]!.connected && entry.open === impl.sent[index]!.open,
  );

type ReplayStats = {
  steps: number;
  actions: Map<string, number>;
  kinds: Map<SpecKind, number>;
};

const createOfflineActionsHarness = (stats: ReplayStats) => {
  const originalFetch = globalThis.fetch;
  let root: Root | undefined;
  let container: HTMLDivElement | undefined;
  let elsewhereButton: HTMLButtonElement | undefined;

  let currentKind: SpecKind = "Merge";
  let currentDecision: PendingDecision = decisionFixture("Merge").decision;
  let currentTriggerLabel = decisionFixture("Merge").triggerLabel;
  let disconnected = false;
  let opens = 0;
  let confirms = 0;
  let openedWhileDisconnected = false;
  let stolen = false;
  let sent: SpecSent[] = [];
  let pendingResolves: Array<() => void> = [];
  let cancelCount = 0;
  let settleCount = 0;

  const recordAction = (name: string): void => {
    stats.steps += 1;
    stats.actions.set(name, (stats.actions.get(name) ?? 0) + 1);
  };

  const render = async (): Promise<void> => {
    assert.ok(root !== undefined, "React root がマウント済みです");
    await act(async () => {
      root!.render(
        createElement(DecisionActions, {
          decision: currentDecision,
          disconnected,
          onResult: () => {},
        }),
      );
    });
  };

  const cleanupMount = async (): Promise<void> => {
    if (root !== undefined) {
      const toUnmount = root;
      root = undefined;
      await act(async () => {
        toUnmount.unmount();
      });
    }
    container?.remove();
    container = undefined;
    elsewhereButton?.remove();
    elsewhereButton = undefined;
  };

  const cleanupAll = async (): Promise<void> => {
    await cleanupMount();
    globalThis.fetch = originalFetch;
    mock.timers.reset();
  };

  const dialogEl = (): HTMLElement | null =>
    container?.querySelector<HTMLElement>('[role="dialog"]') ?? null;

  const triggerEl = (): HTMLButtonElement => {
    assert.ok(container !== undefined);
    const found = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).filter(
      (button) =>
        button.closest('[role="dialog"]') === null &&
        button.getAttribute("aria-label") === currentTriggerLabel,
    );
    assert.equal(found.length, 1, `トリガーボタン「${currentTriggerLabel}」が 1 つある`);
    return found[0]!;
  };

  const dialogButton = (role: "cancel" | "confirm"): HTMLButtonElement | undefined => {
    const buttons = Array.from(dialogEl()?.querySelectorAll<HTMLButtonElement>("button") ?? []);
    return role === "cancel"
      ? buttons.find((button) => button.textContent === "やめる")
      : buttons.find((button) => button.textContent !== "やめる");
  };

  const observeFocus = (): SpecFocus => {
    const active = document.activeElement;
    if (active === null || active === document.body) {
      return "Body";
    }
    if (active === elsewhereButton) {
      return "Elsewhere";
    }
    if (active === triggerEl()) {
      return "Trigger";
    }
    const dialog = dialogEl();
    if (dialog !== null) {
      if (active === dialog.querySelector("h2")) {
        return "Heading";
      }
      if (active === dialogButton("confirm")) {
        return "Confirm";
      }
      if (active === dialogButton("cancel")) {
        return "Cancel";
      }
      const link = dialog.querySelector("a[href]");
      if (link !== null && active === link) {
        return "Link";
      }
    }
    assert.fail(`未知の要素にフォーカスがあります: ${active.outerHTML.slice(0, 120)}`);
  };

  const driver = defineDriver(
    {
      init: { k: itfKind },
      disconnect: {},
      reconnect: {},
      focusTrigger: {},
      focusElsewhere: {},
      open: {},
      pressReport: {},
      focusInDialog: { target: itfDialogFocus },
      confirm: {},
      cancel: {},
      settle: {},
    },
    () => ({
      init: async ({ k }) => {
        installDomEnvironment();
        await cleanupMount();
        mock.timers.reset();
        mock.timers.enable({ apis: ["Date", "setTimeout"], now: NOW.getTime() });

        const fixture = decisionFixture(k);
        currentKind = k;
        currentDecision = fixture.decision;
        currentTriggerLabel = fixture.triggerLabel;
        disconnected = false;
        opens = 0;
        confirms = 0;
        openedWhileDisconnected = false;
        stolen = false;
        sent = [];
        pendingResolves = [];
        stats.kinds.set(k, (stats.kinds.get(k) ?? 0) + 1);

        (globalThis as unknown as { fetch: unknown }).fetch = () => {
          sent.push({ connected: !disconnected, open: opens });
          const responseIndex = settleCount;
          return new Promise((resolve) => {
            pendingResolves.push(() => {
              if (responseIndex % 2 === 0) {
                resolve({ ok: true, json: async () => ({ ok: true }) } as unknown as Response);
              } else {
                resolve({
                  ok: false,
                  json: async () => ({ ok: false, error: "simulated failure" }),
                } as unknown as Response);
              }
            });
          });
        };

        container = document.createElement("div");
        elsewhereButton = document.createElement("button");
        elsewhereButton.type = "button";
        elsewhereButton.textContent = "elsewhere";
        document.body.appendChild(container);
        document.body.appendChild(elsewhereButton);
        root = createRoot(container);
        await render();
        await act(async () => {
          (document.activeElement as HTMLElement | null)?.blur();
        });
      },
      disconnect: async () => {
        recordAction("disconnect");
        disconnected = true;
        await render();
      },
      reconnect: async () => {
        recordAction("reconnect");
        const wasElsewhere = document.activeElement === elsewhereButton;
        disconnected = false;
        await render();
        if (wasElsewhere && document.activeElement !== elsewhereButton) {
          stolen = true;
        }
      },
      focusTrigger: async () => {
        recordAction("focusTrigger");
        const trigger = triggerEl();
        assert.equal(trigger.disabled, false, "focusTrigger はトリガーが有効なときだけ実行されます");
        await act(async () => {
          trigger.focus();
        });
      },
      focusElsewhere: async () => {
        recordAction("focusElsewhere");
        assert.ok(elsewhereButton !== undefined);
        await act(async () => {
          elsewhereButton!.focus();
        });
      },
      open: async () => {
        recordAction("open");
        const trigger = triggerEl();
        await act(async () => {
          trigger.click();
        });
        if (dialogEl() !== null) {
          opens += 1;
          if (disconnected) {
            openedWhileDisconnected = true;
          }
          // 仕様（offlineActions.qnt）は開いた直後 500ms のガードをモデルに含めないため、
          // ダイアログが開いた時点で 500ms を進めて確定可能な状態へそろえる。
          await act(async () => {
            mock.timers.tick(CONFIRM_ACCEPT_DELAY_MS);
          });
        }
      },
      pressReport: () => {
        assert.fail("pressReport は fixed（CONFIRM_REPORT = true）では発火しません");
      },
      focusInDialog: async ({ target }) => {
        recordAction("focusInDialog");
        const dialog = dialogEl();
        assert.ok(dialog !== null, "focusInDialog はダイアログが開いているときだけ実行されます");
        let element: HTMLElement | null | undefined;
        switch (target) {
          case "Heading":
            element = dialog.querySelector<HTMLElement>("h2");
            break;
          case "Confirm":
            element = dialogButton("confirm");
            break;
          case "Cancel":
            element = dialogButton("cancel");
            break;
          case "Link":
            element = dialog.querySelector<HTMLElement>("a[href]");
            break;
        }
        assert.ok(element !== null && element !== undefined, `ダイアログ内に ${target} 要素があります`);
        if (element instanceof HTMLButtonElement) {
          assert.equal(element.disabled, false, `ダイアログ内の ${target} ボタンが有効です`);
        }
        await act(async () => {
          element!.focus();
        });
      },
      confirm: async () => {
        recordAction("confirm");
        const confirmBtn = dialogButton("confirm");
        assert.ok(confirmBtn !== undefined, "確定ボタンがあります");
        assert.equal(confirmBtn.disabled, false, "確定ボタンが有効です");
        confirms += 1;
        await act(async () => {
          confirmBtn.click();
        });
      },
      cancel: async () => {
        recordAction("cancel");
        const useEscape = cancelCount % 2 === 1;
        cancelCount += 1;
        if (useEscape) {
          await act(async () => {
            document.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
          });
        } else {
          const cancelBtn = dialogButton("cancel");
          assert.ok(cancelBtn !== undefined, "やめるボタンがあります");
          assert.equal(cancelBtn.disabled, false, "やめるボタンが有効です");
          await act(async () => {
            cancelBtn.click();
          });
        }
      },
      settle: async () => {
        recordAction("settle");
        assert.equal(pendingResolves.length, 1, "settle 時に未完了の送信が 1 件あります");
        settleCount += 1;
        await act(async () => {
          for (const resolve of pendingResolves.splice(0)) {
            resolve();
          }
        });
      },
      getState: (): ProjectedState => {
        const dialog = dialogEl();
        const busy = pendingResolves.length > 0;
        const trigger = triggerEl();
        assert.equal(
          trigger.disabled,
          busy || disconnected,
          `トリガーの disabled が busy(${busy}) || disconnected(${disconnected}) と一致します`,
        );
        if (dialog !== null) {
          const cancelBtn = dialogButton("cancel");
          const confirmBtn = dialogButton("confirm");
          assert.ok(cancelBtn !== undefined && confirmBtn !== undefined);
          assert.equal(cancelBtn.disabled, busy, "やめるボタンの disabled は busy と一致します");
          assert.equal(
            confirmBtn.disabled,
            busy || disconnected,
            "確定ボタンの disabled は busy || disconnected と一致します",
          );
          const hasLink = dialog.querySelector("a[href]") !== null;
          assert.equal(
            hasLink,
            currentKind === "Merge",
            "確認ダイアログ内のリンク有無が kind == Merge と一致します",
          );
        }
        return {
          kind: currentKind,
          connected: !disconnected,
          busy,
          dialog: dialog !== null,
          focus: observeFocus(),
          opens,
          confirms,
          openedWhileDisconnected,
          stolen,
          sent: sent.map((entry) => ({ ...entry })),
        };
      },
    }),
  );

  return { driver, cleanupAll };
};

test("DecisionActions が offlineActions.qnt（fixed）の 100 トレースと一致する", async () => {
  const stats: ReplayStats = { steps: 0, actions: new Map(), kinds: new Map() };
  const { driver, cleanupAll } = createOfflineActionsHarness(stats);
  try {
    const result = await run({
      spec: SPEC_PATH,
      main: "fixed",
      backend: "rust",
      quintBin: process.env.QUINT_BIN ?? DEFAULT_QUINT_BIN,
      nTraces: N_TRACES,
      maxSteps: MAX_STEPS,
      seed: SEED,
      driver,
      stateCheck: stateCheck(extractSpecState, statesEqual),
    });

    assert.equal(result.tracesReplayed, N_TRACES);
    assert.equal(result.seed, SEED);
    for (const action of MODEL_ACTIONS) {
      assert.ok(
        (stats.actions.get(action) ?? 0) > 0,
        `action "${action}" が 1 回も到達していません`,
      );
    }
    for (const kind of SPEC_KINDS) {
      assert.ok(
        (stats.kinds.get(kind) ?? 0) > 0,
        `kind "${kind}" が 1 回も出現していません`,
      );
    }
  } finally {
    await cleanupAll();
  }
});
