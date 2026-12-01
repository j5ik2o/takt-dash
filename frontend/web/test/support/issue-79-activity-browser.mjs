import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { NOW } from "./fixtures.ts";
import { stateCases } from "./issue-79-activity-fixtures.ts";
import { activityRows, assertActivityRows, assertNoActivityDetails, rowSelector } from "./issue-79-activity-document.mjs";

export const requireE2e = createRequire(new URL("../../../../e2e/package.json", import.meta.url));
const dotColors = { warn: "rgb(217, 102, 26)", idle: "rgb(181, 187, 192)", live: "rgb(15, 139, 141)" };
const warningLabelColor = "rgb(154, 69, 16)";

// この関数は Chrome のページ内で実行するため、モジュールの外部変数を参照しない。
function browserRows(elements) {
  return elements.map((row) => {
    const [time, kind, message] = row.children;
    const text = message?.textContent ?? "";
    const separator = text.indexOf("：");
    return {
      at: time?.getAttribute("datetime"),
      kind: kind?.textContent,
      project: separator < 0 ? "" : text.slice(0, separator),
      summary: separator < 0 ? text : text.slice(separator + 1),
      server: row.lastElementChild?.textContent ?? "",
      href: row.querySelector("a")?.getAttribute("href") ?? null,
    };
  });
}

export const projectPicker = (page) => {
  const name = /^全プロジェクトを選ぶ/;
  return page.getByRole("button", { name }).or(page.getByRole("link", { name }));
};
export const applyButton = (page) => page.getByRole("button", { name: "適用", exact: true });
export const pickerCheckboxes = (page) => page.locator('input[type="checkbox"][name="pid"]');
export const visibleRows = (page) => page.locator(rowSelector + ":visible");
export const candidateName = (page, name) => page.getByRole("checkbox", { name, exact: true });

export async function checkDocumentNavigation(origin) {
  const { chromium, expect } = requireE2e("@playwright/test");
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  try {
    const page = await browser.newPage();
    const requests = [];
    page.on("request", (request) => {
      if (new URL(request.url()).pathname === "/activity") requests.push([request.resourceType(), request.method()]);
    });
    await page.goto(new URL("/decisions", origin).href, { waitUntil: "networkidle" });
    const navigation = page.getByRole("navigation").getByRole("link", { name: "アクティビティ", exact: true });
    assert.equal(requests.length, 0, "クリックの前に一覧を先読みしない");
    await navigation.click();
    await expect(page).toHaveURL(new URL("/activity", origin).href);
    await expect(visibleRows(page)).toHaveCount(100);
    assert.deepEqual(requests, [["document", "GET"]]);
  } finally {
    await browser.close();
  }
}

// 旧URLと新URLで同じ正式名を照合し、安定キーを公開された候補から取得する。
export async function checkProjectKeys(origin, fixture, changeOrder) {
  const { chromium, expect } = requireE2e("@playwright/test");
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  try {
    const page = await browser.newPage({ javaScriptEnabled: false });
    const activity = new URL("/activity", origin);
    const readKeys = async () => {
      await page.goto(activity.href);
      const picker = projectPicker(page);
      await expect(picker).toBeVisible({ timeout: 2_000 });
      await picker.press("Enter");
      const keys = new Map();
      for (const name of new Set(fixture.expected.map((row) => row.project))) {
        const option = candidateName(page, name);
        await expect(option).toHaveCount(1);
        const value = await option.getAttribute("value");
        assert.ok(value);
        keys.set(name, value);
      }
      return keys;
    };
    const keys = await readKeys();
    const [first, second, third, fourth] = fixture.expected;
    assert.notEqual(keys.get(third.project), keys.get(fourth.project), "Unicodeの正規化で別名を併合しない");
    const rowsFor = async (parameters, expected) => {
      const url = new URL(activity);
      url.search = new URLSearchParams(parameters).toString();
      await page.goto(url.href);
      await expect(visibleRows(page)).toHaveCount(expected.length);
      assertActivityRows(await visibleRows(page).evaluateAll(browserRows), expected);
    };
    await rowsFor([["pid", keys.get(first.project)]], [first, second]);
    await rowsFor([["pid", keys.get(first.project)], ["server", second.server.serverId]], [second]);
    await rowsFor([["project", first.project], ["pid", keys.get(third.project)],
      ["kind", "inquiry"], ["kind", "run_started"], ["server", first.server.serverId]], [first, third]);
    await rowsFor([["project", first.project], ["project", third.project],
      ["kind", "inquiry"], ["kind", "run_started"], ["server", first.server.serverId]], [first, third]);
    const known = keys.get(first.project);
    await rowsFor([["pid", known.slice(0, -1) + (known.endsWith("a") ? "b" : "a")]], []);
    await expect(page.getByRole("link", { name: "すべて解除" })).toBeVisible();
    changeOrder();
    assert.deepEqual(await readKeys(), keys, "並び順や略称が変わっても選択値は同じ");
  } finally {
    await browser.close();
  }
}

async function checkCandidates(page, origin, displayed, fixture, calls, initialRequests) {
  const { expect } = requireE2e("@playwright/test");
  const projections = fixture.expected;
  const names = [...new Set(projections.map((row) => row.project))];
  assert.ok(await page.locator('input[type="checkbox"][name="pid"],input[type="checkbox"][name="project"]').count() <= 6,
    "初回のプロジェクト候補は最大6件");
  const before = calls.length;
  const candidateGets = [];
  const record = (request) => {
    if (request.isNavigationRequest() && request.frame() === page.mainFrame()) candidateGets.push(request.method());
  };
  page.on("request", record);
  const opening = projectPicker(page);
  await expect(opening).toBeVisible({ timeout: 2_000 });
  const [response] = await Promise.all([
    page.waitForResponse((entry) => entry.request().isNavigationRequest() && entry.frame() === page.mainFrame()),
    opening.press("Enter"),
  ]);
  page.off("request", record);
  assert.equal(response.status(), 200);
  assert.equal(response.request().resourceType(), "document");
  assert.deepEqual(candidateGets, ["GET"]);
  assertNoActivityDetails(await response.text());
  assert.deepEqual(calls.slice(before).filter((call) => call === "GetOverview" || call === "GetActivity"), []);
  const pickerUrl = page.url();
  assert.ok(!initialRequests.some((request) => request.pathname === new URL(pickerUrl).pathname), "候補を先読みしない");
  const boxes = pickerCheckboxes(page);
  await expect(boxes).toHaveCount(names.length);
  const ids = new Map();
  const aliases = new Set();
  for (const name of names) {
    const checkbox = candidateName(page, name);
    await expect(checkbox).toHaveCount(1);
    assert.equal(await checkbox.evaluate((node) => node.labels?.[0]?.textContent), name);
    const id = await checkbox.getAttribute("value");
    assert.ok(id && id !== name);
    ids.set(name, id);
    const label = displayed[projections.findIndex((row) => row.project === name)].project;
    assert.ok(label && Buffer.byteLength(label) <= 24);
    assert.ok(!aliases.has(label), "候補を略称で見分けられる");
    aliases.add(label);
    if (label !== name) {
      assert.equal(await checkbox.evaluate((node, short) => {
        const label = node.labels?.[0];
        return (node.closest("li,tr") ?? label?.parentElement)?.textContent.includes(short) ?? false;
      }, label), true, "行と候補で同じ略称を使う");
    }
  }
  assert.equal(new Set(ids.values()).size, names.length);
  for (const server of fixture.state.servers) {
    await expect(page.getByText(server.name, { exact: true }).first()).toBeVisible();
  }
  assert.ok(displayed.every((row, index) => Buffer.byteLength(row.server) <= 24 && row.project
    === displayed[projections.findIndex((event) => event.project === projections[index].project)].project));
  // 候補ページを開いた応答と初回の裏で行われた要求を別に数える。
  assert.ok(new URL(pickerUrl, origin).pathname !== "/activity");

  if (names.length === 100) {
    // 100個すべての選択値が、その正式名の1行だけを選ぶ。
    const { JSDOM } = await import("jsdom");
    for (let start = 0; start < names.length; start += 8) {
      await Promise.all(names.slice(start, start + 8).map(async (name) => {
        const url = new URL("/activity", origin);
        url.searchParams.set("pid", ids.get(name));
        const result = await page.request.get(url.href);
        assert.equal(result.status(), 200);
        const dom = new JSDOM(await result.text());
        try {
          const rows = activityRows([...dom.window.document.querySelectorAll(rowSelector)]);
          assertActivityRows(rows, projections.filter((row) => row.project === name));
        } finally {
          dom.window.close();
        }
      }));
    }
    const lastName = names.at(-1);
    const last = candidateName(page, lastName);
    await candidateName(page, names.at(-2)).focus();
    await page.keyboard.press("Tab");
    await expect(last).toBeFocused();
    await last.press("Space");
    await expect(last).toBeChecked();
    await applyButton(page).press("Enter");
    await expect(visibleRows(page)).toHaveCount(1);
    assertActivityRows(await visibleRows(page).evaluateAll(browserRows), projections.filter((row) => row.project === lastName));

    await page.goto(pickerUrl);
    for (const checkbox of await pickerCheckboxes(page).all()) await checkbox.check();
    await applyButton(page).press("Enter");
    await expect(visibleRows(page)).toHaveCount(100);
    const allSelected = page.url();
    assert.ok(new URL(allSelected).searchParams.getAll("pid").length <= 6, "全選択の値をURLに列挙しない");
    await projectPicker(page).press("Enter");
    await expect(page.locator('input[name="pid"]:checked')).toHaveCount(100);
    await candidateName(page, lastName).uncheck();
    await applyButton(page).press("Enter");
    const allButOne = page.url();
    assert.notEqual(allButOne, allSelected);
    await expect(visibleRows(page)).toHaveCount(99);
    // 候補文書を1つ挟む。明示 GET も行い、ブラウザーのキャッシュだけで成功しないようにする。
    await page.goBack();
    await page.goBack();
    await expect(page).toHaveURL(allSelected);
    await page.reload();
    await expect(visibleRows(page)).toHaveCount(100);
    await projectPicker(page).press("Enter");
    await expect(page.locator('input[name="pid"]:checked')).toHaveCount(100);
  }
}

/**
 * @param {import("node:test").TestContext} t
 * @param {string} origin
 * @param {ReturnType<import("./issue-79-activity-fixtures.ts").activityFixture>} fixture
 * @param {string[]} calls
 * @param {(() => void) | undefined} installStateCases
 */
export async function checkActivityInChrome(t, origin, fixture, calls, installStateCases) {
  const { chromium, expect } = requireE2e("@playwright/test");
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 }, reducedMotion: "no-preference" });
  // HTTP 側と Date を揃え、実際のタイマーと Performance API はそのまま使う。
  await page.addInitScript((now) => {
    const DateAtRuntime = globalThis.Date;
    globalThis.Date = new Proxy(DateAtRuntime, {
      construct(target, args, newTarget) {
        return Reflect.construct(target, args.length === 0 ? [now] : args, newTarget);
      },
      apply() {
        return new DateAtRuntime(now).toString();
      },
      get(target, key, receiver) {
        return key === "now" ? () => now : Reflect.get(target, key, receiver);
      },
    });
  }, NOW.getTime());
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error" && /hydrat|server rendered|Minified React error #/i.test(message.text())) {
      errors.push(message.text());
    }
  });
  const url = (path) => new URL(path, origin).href;
  const rows = page.locator("ul.events > li.ev:visible");
  const decisionLink = () => rows.first().getByRole("link", { name: "判断待ち一覧を見る", exact: true });
  await page.goto(url("/activity"));
  await t.test("Chrome で100行の意味と読み上げ順を保つ", async () => {
    await expect(rows).toHaveCount(100);
    const fields = await rows.evaluateAll(browserRows);
    assertActivityRows(fields, fixture.expected);
    const snapshot = await rows.first().ariaSnapshot();
    let preceding = -1;
    const inquiry = fixture.expected[0];
    for (const label of ["16:30", "問い合わせ", inquiry.summary, "判断待ち一覧を見る", fields[0].server]) {
      const position = snapshot.indexOf(label, preceding + 1);
      assert.ok(position > preceding, "可視の列とリンクが DOM 順に読み上げられる");
      preceding = position;
    }
  });

  await t.test("JS無効の初回でも100行を読み、候補の正式名を文書GETで開ける", async (browserTest) => {
    const off = await browser.newPage({ javaScriptEnabled: false });
    try {
      const requests = [];
      off.on("request", (request) => requests.push(new URL(request.url())));
      const before = calls.length;
      await off.goto(url("/activity"), { waitUntil: "networkidle" });
      await browserTest.test("JavaScriptなしの可視100行", async () => {
        await expect(visibleRows(off)).toHaveCount(100, { timeout: 2_000 });
        assertActivityRows(await visibleRows(off).evaluateAll(browserRows), fixture.expected);
        assert.equal(requests.filter((request) => request.pathname === "/activity").length, 1);
        assert.equal(calls.slice(before).filter((call) => call === "GetActivity").length, 1);
      });
      await browserTest.test("正式名・全候補・安定キー・選択と戻る", async () => {
        const displayed = await rows.evaluateAll(browserRows);
        await checkCandidates(off, origin, displayed, fixture, calls, [...requests]);
      });
    } finally {
      await off.close();
    }
  });

  if (installStateCases) {
    for (const width of [1280, 390]) {
      await t.test(`Chrome ${width}px で種類列・リンク・状態点が重なりや動きなく読める`, async () => {
        await page.setViewportSize({ width, height: 900 });
        const metrics = await rows.evaluateAll((elements) => elements.map((row) => {
          const [time, kind, summary] = row.children;
          const link = row.querySelector("a");
          const server = row.lastElementChild;
          const textBounds = (element) => {
            const text = document.createRange();
            text.selectNodeContents(element);
            return [...text.getClientRects()].filter((rect) => rect.width > 0 && rect.height > 0);
          };
          const overlaps = (a, b) =>
            a.right > b.left + 1 && b.right > a.left + 1 && a.bottom > b.top + 1 && b.bottom > a.top + 1;
          const rect = kind.getBoundingClientRect();
          const dot = getComputedStyle(kind, "::before");
          return {
            label: kind.textContent, scrollWidth: kind.scrollWidth, clientWidth: kind.clientWidth,
            labelFits: textBounds(kind).every((text) => text.left >= rect.left - 1 && text.right <= rect.right + 1),
            overlaps: textBounds(kind).some((kindText) => textBounds(summary).some((body) => overlaps(kindText, body)))
              || link !== null && [time, kind, summary, server].some((element) =>
                textBounds(element).some((part) => overlaps(link.getBoundingClientRect(), part))),
            dot: [dot.content, dot.backgroundColor, dot.width, dot.height, dot.animationName],
            labelColor: getComputedStyle(kind).color,
            kindTabIndex: kind.tabIndex, decorativeChildren: kind.children.length,
          };
        }));
        assert.equal(metrics.length, 100);
        for (const metric of metrics) {
          assert.ok(metric.clientWidth > 0 && metric.scrollWidth <= metric.clientWidth + 1 && metric.labelFits, metric.label);
          assert.equal(metric.overlaps, false, metric.label);
        }
        const link = decisionLink();
        await link.focus();
        await expect(link).toBeFocused();
        await link.press("Shift+Tab");
        await expect(link).not.toBeFocused();
        await page.keyboard.press("Tab");
        await expect(link).toBeFocused();

        const colors = [dotColors.warn, dotColors.idle, dotColors.live];
        assert.deepEqual(metrics.slice(0, 3).map((metric) => [metric.dot, metric.kindTabIndex, metric.decorativeChildren]),
          colors.map((color) => [['""', color, "10px", "10px", "none"], -1, 0]));
        assert.equal(metrics[0].labelColor, warningLabelColor, "問い合わせはラベルも警告色になる");
        assert.notEqual(metrics[1].labelColor, metrics[0].labelColor);
        assert.notEqual(metrics[2].labelColor, metrics[0].labelColor);
      });
    }
    await t.test("Chrome で判断待ちの原文・件数と2回の履歴復元を確認する", async () => {
      await page.setViewportSize({ width: 1280, height: 900 });
      const apply = page.getByRole("button", { name: "適用", exact: true });
      const selected = (kind) => page.locator(`input[name="kind"][value="${kind}"]:visible`);
      const first = url("/activity?kind=task_completed");
      const second = url("/activity?kind=inquiry");
      await selected("task_completed").check();
      await apply.click();
      await expect(page).toHaveURL(first);
      await expect(rows).toHaveCount(49);
      await selected("task_completed").uncheck();
      await selected("inquiry").check();
      await apply.click();
      await expect(page).toHaveURL(second);
      await expect(rows).toHaveCount(1);
      const nav = page.getByRole("navigation").filter({ has: page.getByRole("link", { name: /判断待ち/ }) });
      await expect(nav.getByText("1件", { exact: true })).toBeVisible();
      await decisionLink().press("Enter");
      await expect(page).toHaveURL(url("/decisions"));
      // 改行や空白を正規化せず、合成問い合わせの原文全体を確認する。
      await expect.poll(() => page.locator(".tray-item .desc").first().textContent()).toBe(fixture.inquiry.body);
      await expect(page.getByRole("button", { name: "今週", exact: true })).toBeEnabled();
      await page.goBack();
      await expect(page).toHaveURL(second);
      await expect(selected("inquiry")).toBeChecked();
      await expect(rows).toHaveCount(1);
      await page.goBack();
      await expect(page).toHaveURL(first);
      await expect(selected("task_completed")).toBeChecked();
      await expect(rows).toHaveCount(49);
    });
  }
  await t.test("Chrome の初回表示で hydration のエラーを出さない", () => {
    assert.deepEqual(errors, []);
  });
  if (installStateCases) {
    await t.test("Chrome で復帰・切断・失敗・待機の状態を種類名と静止した点で区別する", async () => {
      installStateCases();
      await page.goto(url("/activity"));
      await expect(rows).toHaveCount(stateCases.length);
      const states = await rows.evaluateAll((elements, warningColor) => elements.map((row) => {
        const kind = row.children[1];
        const dot = getComputedStyle(kind, "::before");
        return [kind.textContent, dot.backgroundColor, dot.animationName, getComputedStyle(kind).color === warningColor];
      }), warningLabelColor);
      assert.deepEqual(states, stateCases.map(([, label, state]) => [label, dotColors[state], "none", state === "warn"]));
    });
  }
}
