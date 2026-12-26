import { request as httpRequest } from "node:http";
import { randomUUID } from "node:crypto";
import { copyFile, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { createRun, digest, fail, localFetch, prepareMedia, repoRoot, runChild, until, validateRun } from "./runtime.mjs";

// Use the exact candidate archive and a local, operator-pinned release directory.
export async function checkServerUpgrade({
  root, launch, stop, api, request, enroll, admin, check, generator, version, template, templateHash,
}) {
  const previous = join(repoRoot, "target/upgrade-baseline");
  const oldVersion = (await readFile(join(previous, "version"), "utf8")).trim();
  const oldTemplate = join(previous, "WeComArchive.exe");
  const oldHash = digest(await readFile(oldTemplate));
  const linux = "WeComArchive-linux-x86_64.tar.gz";
  const windows = "WeComArchive.exe";
  const release = join(root, "release");
  const data = "/tmp/test/upgrade";
  await mkdir(release);
  await copyFile(join(repoRoot, "artifacts", linux), join(release, linux));
  const options = {
    template: oldTemplate, templateHash: oldHash, version: oldVersion,
    extra: ["--mount", "type=bind,source=" + join(previous, "wecom-archive-server") + ",target=/usr/local/bin/wecom-archive-server,readonly",
      "--mount", "type=bind,source=" + release + ",target=/release,readonly", "-e", "WECOM_ARCHIVE_RELEASE_DIR=/release"],
  };
  const origin = await launch(data, options);
  const path = "/server-update";
  const update = body => api(path, admin, "POST", body);
  const phase = expected => until(async () => {
    let state;
    try { state = await api(path); } catch { return false; }
    if (state.phase === expected) return state;
    if (["checking", "downloading", "draining"].includes(state.phase)) return false;
    throw fail("UNEXPECTED_UPDATE_" + state.phase);
  }, 90000);
  async function offer(fault) {
    if (fault === "startup") await writeFile(join(release, windows), "invalid template");
    else await copyFile(template, join(release, windows));
    const assets = [];
    for (const name of [linux, windows]) {
      const bytes = await readFile(join(release, name));
      assets.push({
        name, size: bytes.length,
        digest: "sha256:" + (fault === "hash" && name === linux ? "0".repeat(64) : digest(bytes)),
        browser_download_url: "https://github.com/TorbenXiong/wecom-archive/releases/download/" + version + "/" + name,
      });
    }
    await writeFile(join(release, "release.json"), JSON.stringify({ tag_name: version, draft: false, prerelease: false, assets }));
    await update({ action: "check" });
    const choice = await phase("available");
    check("VERSION_OFFER", choice.version === version);
    return { action: "install", version, confirmation: choice.confirmation };
  }
  check("UPGRADE_BASE", (await api("/health")).version === oldVersion);
  await request(path, null, "GET", undefined, 401);
  await request(path, admin, "POST", { action: "install", url: "https://invalid.example", version, confirmation: randomUUID() }, 422);
  await api("/enterprise/config", admin, "PUT", {
    organizationName: "Synthetic upgrade", uploadUrl: origin, serverLogLevel: "off", collectorLogLevel: "off",
  });
  const device = await enroll(oldHash);
  await request(path, device.uploadToken, "GET", undefined, 401);
  const damaged = await offer("hash");
  await api("/settings/super-admin", admin, "PUT", { enabled: false });
  await request(path, admin, "POST", damaged, 403);
  await api("/settings/super-admin", admin, "PUT", { enabled: true });
  await request(path, admin, "POST", { ...damaged, confirmation: randomUUID() }, 409);
  await update(damaged);
  await phase("downloadFailed");
  check("DIGEST_REJECTED", (await api("/health")).version === oldVersion);
  const fixtures = await createRun();
  try {
    const { organizationId, keyId, publicKeyHex } = device;
    await writeFile(join(fixtures, "enrollment.json"), JSON.stringify({ organizationId, keyId, publicKeyHex }), { flag: "wx" });
    await prepareMedia(fixtures);
    await runChild(generator, [fixtures]);
    const seed = await api("/imports/json", admin, "POST", await readFile(join(fixtures, "fixture-0.json")));
    check("UPGRADE_SEED", seed.inserted === 6200);
    await update(await offer("startup"));
    await phase("rolledBack");
    check("STARTUP_ROLLBACK", (await api("/health")).version === oldVersion &&
      (await api("/archive/summary")).message_count === 6200);
    const next = await offer("none");
    const bytes = await readFile(join(fixtures, "fixture-1.wca"));
    const envelope = JSON.parse(bytes);
    const route = "/collector-uploads/" + randomUUID();
    const upload = httpRequest(origin + "/api/v1" + route, {
      method: "POST", signal: AbortSignal.timeout(90000),
      headers: {
        Authorization: "Bearer " + device.uploadToken, "Content-Length": bytes.length,
        "X-Collector-Export-Id": envelope.export_id, "X-Collector-Content-Sha256": envelope.plaintext_sha256,
        "Content-Type": "application/octet-stream",
      },
    });
    const received = new Promise(resolve => {
      upload.on("error", () => resolve(false));
      upload.on("response", res => { res.resume(); resolve(res.statusCode === 202); });
    });
    try {
      upload.write(bytes.subarray(0, 128));
      await until(async () => (await api(route, device.uploadToken).catch(() => ({}))).status === "receiving");
      await update(next);
      await until(async () => {
        try { await localFetch(origin, "/api/v1/health", { signal: AbortSignal.timeout(1000) }); return false; }
        catch { return true; }
      });
      upload.end(bytes.subarray(128));
      check("DRAIN_ACTIVE_UPLOAD", await received);
    } finally {
      upload.destroy();
    }
    await phase("completed");
    const receipt = await api(route, device.uploadToken);
    check("UPGRADE_COMMIT", (await api("/health")).version === version && receipt.status === "completed" &&
      (await api("/archive/summary")).message_count === 6201);
    await enroll(templateHash);
    await stop();
    await launch(data, options);
    check("ACTIVE_AFTER_RESTART", (await api("/health")).version === version &&
      (await api("/archive/summary")).message_count === 6201);
    await update({ action: "check" });
    await phase("latest");
    await stop();
  } finally {
    await validateRun(fixtures);
    await rm(fixtures, { recursive: true });
  }
}
