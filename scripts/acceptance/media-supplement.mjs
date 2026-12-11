import { readFile, readdir } from "node:fs/promises";
import { join } from "node:path";
import { connect, digest, fail, localFetch } from "./runtime.mjs";

export async function mediaSupplementCases({ root, desktop, check }) {
  let session = await desktop.start("supplement");
  const config = await desktop.api(session, "/api/v1/enterprise/config", {
    organizationName: "Synthetic supplement acceptance", uploadUrl: session.origin,
    superAdminEnabled: true, dataRedaction: false, serverLogLevel: "off", collectorLogLevel: "off",
    collectorSchedule: { mode: "disabled", intervalMinutes: 60, dailyTime: "02:00" },
  }, "PUT");
  if (config.status !== 200) throw fail("SYNTHETIC_CONFIG_FAILED");
  let auth = await desktop.auth(session);
  const request = (path, options = {}) => localFetch(session.origin, path, {
    ...options, headers: { Authorization: auth, ...options.headers },
  });
  const rows = async () => (await request("/api/v1/messages?conversation_id=R%3Aacceptance-000&limit=10")).json();
  const summary = async () => (await request("/api/v1/archive/summary")).json();
  const importFixture = async (name) => {
    const response = await request("/api/v1/imports/json", {
      method: "POST", body: await readFile(join(root, name)),
    });
    if (!response.ok) throw fail("SUPPLEMENT_FIXTURE_IMPORT_FAILED");
    return response.json();
  };
  const route = (index, name) => `/api/v1/messages/acceptance-supplement-${index}/media/0/supplement?${new URLSearchParams({ name })}`;
  const samples = [
    { input: "source-image.png", name: "fixture.png", kind: "图片" },
    { input: "source-file.txt", name: "fixture.txt", kind: "文件" },
  ];
  for (const sample of samples) {
    sample.path = join(root, sample.name);
    sample.bytes = await readFile(sample.path);
    sample.hash = digest(sample.bytes);
  }
  check("media-supplement-seed", (await importFixture("fixture-supplement.json")).inserted === 2);
  const before = await rows();
  check("media-supplement-missing-before", before.length === 2 && before.every(row =>
    row.media[0].integrity === "missing" && !row.media[0].content_hash));
  const anonymous = await localFetch(session.origin, route(1, samples[1].name), { method: "POST", body: samples[1].bytes });
  check("media-supplement-requires-authentication", anonymous.status === 401);
  await anonymous.arrayBuffer();
  const invalidName = await request(route(1, "../escape.txt"), { method: "POST", body: samples[1].bytes });
  check("media-supplement-rejects-path-name", !invalidName.ok);
  await invalidName.arrayBuffer();
  const rejected = await request(route(0, "fixture.png"), { method: "POST", body: samples[1].bytes });
  check("media-supplement-rejects-nonimage", !rejected.ok && (await rows()).every(row => !row.media[0].content_hash));
  await rejected.arrayBuffer();

  const c = await connect(session.debugPort, session.port);
  try {
    await c.send("Page.enable");
    await c.send("Page.setInterceptFileChooserDialog", { enabled: true });
    await c.evaluate("[...document.querySelectorAll('.primary-nav button')].find(b=>b.textContent.trim()==='会话').click()");
    for (const [index, sample] of samples.entries()) {
      const scope = `document.querySelector("[data-message-id=acceptance-supplement-${index}]")`;
      const selector = `button[aria-label="补传${sample.kind} ${sample.input}"]`;
      const button = `(${scope})?.querySelector(${JSON.stringify(selector)})`;
      await c.wait(`!!(${button}) && !(${button}).disabled`);
      const [chooser] = await Promise.all([
        c.waitForEvent("Page.fileChooserOpened"),
        c.send("Runtime.evaluate", { expression: `(${button}).click()`, userGesture: true }),
      ]);
      check(`media-supplement-${index}-direct-file-picker`, chooser.mode === "selectSingle" && Number.isInteger(chooser.backendNodeId));
      await c.send("DOM.setFileInputFiles", { backendNodeId: chooser.backendNodeId, files: [sample.path] });
      await c.wait(`(${scope})?.textContent.includes('人工补传')`);
      const openLabel = index === 0 ? "查看图片 fixture.png" : "打开附件 fixture.txt";
      await c.wait(`!!(${scope})?.querySelector(${JSON.stringify(`button[aria-label="${openLabel}"]`)})`);
      check(`media-supplement-${index}-native-ui`);
    }
  } finally {
    c.close();
  }
  const after = await rows();
  check("media-supplement-original-message-identity", before.every(old => {
    const current = after.find(row => row.stable_message_id === old.stable_message_id);
    const index = Number(old.stable_message_id.slice(-1));
    const media = current?.media[0];
    return current && current.sent_at === old.sent_at && current.sender_id === old.sender_id
      && current.conversation_id === old.conversation_id && media.original_name === old.media[0].original_name
      && media.content_hash === samples[index].hash && media.integrity === "verified"
      && media.missing_reason == null && media.manual_supplement?.file_name === samples[index].name
      && media.manual_supplement.source_verified === (index === 0);
  }));
  for (const [index, sample] of samples.entries()) {
    const served = await request(`/api/v1/media/${sample.hash}`);
    check(`media-supplement-${index}-durable-bytes`, served.ok && digest(Buffer.from(await served.arrayBuffer())) === sample.hash
      && digest(await readFile(join(session.dataRoot, "media", sample.hash))) === sample.hash);
  }
  const health = await (await request("/api/v1/archive/health")).json();
  check("media-supplement-clears-current-missing-count", health.missingMedia === 0);
  const revision = (await summary()).revision;
  const retry = await request(route(1, samples[1].name), { method: "POST", body: samples[1].bytes });
  check("media-supplement-idempotent-retry", retry.ok && (await retry.json()).media.content_hash === samples[1].hash
    && (await summary()).revision === revision);
  const conflict = await request(route(1, "other.txt"), { method: "POST", body: Buffer.from("other synthetic content") });
  check("media-supplement-rejects-overwrite", conflict.status === 409 && (await summary()).revision === revision);
  await conflict.arrayBuffer();
  const temporaryFiles = await readdir(join(session.dataRoot, "imports"));
  check("media-supplement-cleans-upload-files", temporaryFiles.every(name => !name.endsWith(".media") && !name.endsWith(".partial")));
  await desktop.stop(session);
  session = await desktop.start("supplement");
  auth = await desktop.auth(session);
  const reopened = await rows();
  check("media-supplement-survives-restart", reopened.length === 2 && reopened.every(row => row.media[0].manual_supplement));
  await importFixture("fixture-supplement-missing-again.json");
  check("media-supplement-retained-on-missing-recollection", (await rows()).every(row => row.media[0].manual_supplement));
  await importFixture("fixture-supplement-collected.json");
  check("media-supplement-replaced-by-source", (await rows()).every(row =>
    row.media[0].integrity === "verified" && !row.media[0].manual_supplement));
  await desktop.stop(session);
}
