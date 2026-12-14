import { readFile, readdir } from "node:fs/promises";
import { join } from "node:path";
import { connect, localFetch } from "./runtime.mjs";

export async function exportPickerCases({ root, desktop, check }) {
  const session = await desktop.start("picker");
  const auth = await desktop.auth(session);
  const c = await connect(session.debugPort, session.port);
  const click = (text, scope = "button") => c.evaluate(
    `[...document.querySelectorAll('${scope}')].find(e => e.textContent.trim() === '${text}').click()`);
  const set = (selector, value) => c.evaluate(`(() => {
    const input = document.querySelector('${selector}');
    const select = input instanceof HTMLSelectElement;
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), 'value').set.call(input, '${value}');
    input.dispatchEvent(new Event(select ? 'change' : 'input', { bubbles: true }));
  })()`);
  const summary = (matches, selected) => c.evaluate(
    `document.querySelector('.picker-summary span')?.textContent === '匹配 ${matches} 个 · 共选 ${selected} 个'`);
  try {
    await click("设置", ".primary-nav button");
    await c.wait("!!document.querySelector('.settings-toggle-row input')");
    await c.evaluate("document.querySelector('.settings-toggle-row input:not(:checked)')?.click()");
    await c.wait("!!document.querySelector('.settings-toggle-row input:checked:enabled')");
    const imported = await localFetch(session.origin, "/api/v1/imports/json", {
      method: "POST", headers: { Authorization: auth }, body: await readFile(join(root, "fixture-picker.json")),
    });
    check("picker-import", imported.ok && (await imported.json()).inserted === 405);
    await click("会话", ".primary-nav button");
    await c.wait("document.querySelectorAll('.conversation-item').length === 50");
    await set('[aria-label="打开全局搜索"]', "定位记录000");
    await c.wait("document.querySelectorAll('.global-search-item').length === 1");
    await c.evaluate("document.querySelector('.global-search-item').click()");
    await c.wait("!!document.querySelector('[data-message-id=picker-000].highlighted')");
    await click("导出", ".conversation-footer button");
    await c.wait("!!document.querySelector('.export-dialog-card')");
    await c.send("Network.enable");
    await c.send("Network.setBlockedURLs", { urls: ["*/api/v1/conversations?*offset=200"] });
    await click("按会话（多选）", ".export-dialog-options label");
    await c.wait("!!document.querySelector('.export-conversation-picker [role=alert]')");
    check("picker-incomplete-page", await c.evaluate(
      "document.querySelector('.export-conversation-picker [role=alert]').textContent.includes('第 201 个') && !!document.querySelector('.picker-replace:disabled')"));
    await set(".picker-keywords input", "答疑 售后");
    await c.send("Network.setBlockedURLs", { urls: ["*/api/v1/conversations?limit=200&offset=200"] });
    await click("重新加载", ".export-conversation-picker button");
    await c.wait("!!document.querySelector('.picker-replace:enabled')");
    await c.send("Network.setBlockedURLs", { urls: [] });
    check("picker-retry-smaller-page", await summary(405, 1) && await c.evaluate(
      "document.querySelector('.picker-keywords input').value === '答疑 售后' && document.querySelectorAll('.conversation-item').length === 51"));
    check("picker-search-selection-count", await c.evaluate("document.querySelector('.estimate-grid dd').textContent === '1'"));
    await click("群会话 203", ".picker-kinds button");
    await click("系统会话 202", ".picker-kinds button");
    await click("全选匹配", ".picker-actions button");
    await click("群会话 203", ".picker-kinds button");
    await click("取消匹配", ".picker-actions button");
    check("picker-multiple-kinds", await summary(202, 203) && await c.evaluate(
      "document.querySelector('.picker-summary strong').textContent.includes('筛选外 203 个')"));
    await click("重置筛选");
    await set(".picker-filters select", "selected");
    await click("下一页", ".picker-pages button");
    await click("下一页", ".picker-pages button");
    check("picker-last-page", await c.evaluate(
      "document.querySelectorAll('.picker-rows input:checked').length === 3 && document.querySelector('.picker-rows').textContent.includes('答疑 000')"));
    await click("清空已选");
    await click("开始导出");
    await c.wait("document.querySelector('.export-dialog-card .inline-error')?.textContent.includes('请至少选择')");
    check("picker-empty-selection");
    await click("重置筛选");
    await click("群会话 203", ".picker-kinds button");
    await set('[aria-label="最少消息数"]', "1e");
    check("picker-incomplete-number", await c.evaluate("!!document.querySelector('.picker-replace:disabled')"));
    await set('[aria-label="最少消息数"]', "2");
    await set('[aria-label="最多消息数"]', "1");
    check("picker-invalid-range", await c.evaluate("!!document.querySelector('.picker-rows [role=alert]') && !!document.querySelector('.picker-replace:disabled')"));
    await set('[aria-label="最少消息数"]', "1");
    await set(".picker-keywords input", "答疑，售后");
    await set(".picker-keywords label:last-child input", "002 004");
    await click("仅选匹配");
    check("picker-filter-replace", await summary(201, 201));
    await set(".picker-keywords input", "000");
    await click("反选匹配");
    check("picker-invert", await summary(1, 200));
    await click("按日期", ".export-dialog-options label");
    await set(".export-date-range input", "2027-01-01");
    await click("按会话（多选）", ".export-dialog-options label");
    await c.wait("!!document.querySelector('.picker-replace:enabled')");
    await set(".picker-filters select", "selected");
    check("picker-retain-selection", await summary(200, 200));
    await c.evaluate("for (const box of document.querySelectorAll('.export-presentation-options input:checked')) box.click()");
    await click("开始导出");
    await c.wait("!document.querySelector('.export-dialog-card')");
    const folder = join(session.dataRoot, "exports");
    const files = await readdir(folder);
    check("picker-single-json", files.length === 1 && files[0].endsWith(".json"));
    const result = JSON.parse(await readFile(join(folder, files[0]), "utf8"));
    const actual = result.batches.flatMap(batch => batch.messages.map(row => row.conversation_id)).sort();
    const expected = Array.from({ length: 200 }, (_, i) => "R:picker-" + String(6 + 2 * i).padStart(3, "0"));
    check("picker-export-exact-ids", JSON.stringify(actual) === JSON.stringify(expected));
    // Keep the sidebar on its old revision while the archive grows between attempts.
    const sidebar = "*/api/v1/conversations?limit=50&offset=0";
    await c.send("Network.setBlockedURLs", { urls: [sidebar, "*/api/v1/conversations?*offset=200"] });
    await click("导出", ".conversation-footer button");
    await c.wait("!!document.querySelector('.export-conversation-picker [role=alert]')");
    const added = await desktop.upload(session, "fixture-1.json");
    const updated = (await desktop.api(session, "/api/v1/archive/summary")).value;
    check("picker-archive-growth", added.status === 200 && updated.conversation_count > 405);
    await c.wait("!!document.querySelector('.conversation-load-more [role=alert]')");
    await c.send("Network.setBlockedURLs", { urls: [sidebar] });
    await click("重新加载", ".export-conversation-picker button");
    await c.wait("!!document.querySelector('.picker-replace:enabled, .export-conversation-picker [role=alert]')");
    check("picker-retry-fresh-summary", await summary(updated.conversation_count, 1));
    await c.send("Network.setBlockedURLs", { urls: [] });
    await c.evaluate("document.querySelector('[aria-label=关闭导出弹窗]').click()");
    for (const path of ["/api/v1/exports/start", "/api/v1/exports"]) {
      const oversized = await localFetch(session.origin, path, {
        method: "POST", headers: { Authorization: auth, "Content-Type": "application/json" },
        body: JSON.stringify({ scope: "selected_conversations", format: "json", conversationIds: ["x".repeat(1024 * 1024)] }),
      });
      await oversized.arrayBuffer();
      check("picker-request-limit-" + path.split("/").at(-1), oversized.status === 413);
    }
  } finally {
    c.close();
    await desktop.stop(session);
  }
}
