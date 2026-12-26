import { execFile } from "node:child_process";
import { constants, createPublicKey, randomUUID, verify } from "node:crypto";
import { readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";
import { readDownload } from "../../src/lib/remote-workspace.ts";
import { checkServerUpgrade } from "./linux-upgrade.mjs";
import { createRun, digest, fail, localFetch, prepareMedia, repoRoot, runChild, until, validateRun } from "./runtime.mjs";

const image = process.argv[2];
if (!image || image.startsWith("-") || process.platform !== "win32") throw fail("WINDOWS_AND_LOCAL_IMAGE_REQUIRED");
const template = join(repoRoot, "target/release/WeComArchive.exe");
const generator = join(repoRoot, "target/debug/examples/acceptance-fixtures.exe");
const version = JSON.parse(await readFile(join(repoRoot, "package.json"))).version;
const templateHash = digest(await readFile(template));
const name = "wca-test-" + randomUUID();
const root = await createRun();
const exec = promisify(execFile);
const shared = [
  "--pull=never", "--cap-drop=ALL", "--security-opt=no-new-privileges", "--read-only",
  "-v", name + ":/tmp", "-e", "WECOM_ARCHIVE_MASTER_KEY_FILE=/tmp/test/master.key",
  "-e", "WECOM_ARCHIVE_INITIAL_TOKEN_FILE=/tmp/test/initial.token",
  "-e", "WECOM_ARCHIVE_SERVER_DATA=/tmp/test/data",
];
let admin;
let origin;
let container;
let volume;
let stage = "initialization";

function check(id, ok) {
  if (!ok) throw fail(id);
  console.log("PASS", id);
}
async function docker(...args) {
  const { stdout } = await exec("docker", args, { timeout: 90000, windowsHide: true });
  return stdout.trim();
}
async function offline(command) {
  return docker("run", "--rm", "--network=none", ...shared, "--entrypoint=/bin/sh", image, "-ec", command);
}
async function launch(data, baseline) {
  container = await docker("run", "-d", ...shared, "-p", "127.0.0.1::9812",
    ...(baseline?.extra ?? []),
    "--mount", "type=bind,source=" + (baseline?.template ?? template) + ",target=/template.exe,readonly",
    "-e", "WECOM_ARCHIVE_SERVER_LISTEN=0.0.0.0:9812", "-e", "WECOM_ARCHIVE_SERVER_ALLOW_REMOTE=true",
    "-e", "WECOM_ARCHIVE_SERVER_DATA=" + data,
    "-e", "WECOM_ARCHIVE_COLLECTOR_TEMPLATE=/template.exe",
    "-e", "WECOM_ARCHIVE_COLLECTOR_SHA256=" + (baseline?.templateHash ?? templateHash),
    "-e", "WECOM_ARCHIVE_COLLECTOR_VERSION=" + (baseline?.version ?? version),
    image);
  const endpoint = await docker("port", container, "9812/tcp");
  if (!/^127\.0\.0\.1:\d+$/.test(endpoint)) throw fail("LISTENER");
  origin = "http://" + endpoint;
  await until(async () => {
    try { return (await localFetch(origin, "/api/v1/health", { signal: AbortSignal.timeout(1000) })).ok; }
    catch { return false; }
  });
  return origin;
}
async function stop() {
  await docker("stop", "-t", "60", container);
  check("SHUTDOWN", await docker("inspect", "--format={{.State.ExitCode}}", container) === "0");
  await docker("rm", container);
  container = undefined;
}
async function request(path, token, method, body, status, extra = {}) {
  const headers = token ? { Authorization: "Bearer " + token, ...extra } : extra;
  if (body !== undefined && !Buffer.isBuffer(body)) {
    headers["Content-Type"] = "application/json";
    body = JSON.stringify(body);
  }
  const response = await localFetch(origin, "/api/v1" + path, { method, headers, body });
  if (response.status !== status) throw fail("HTTP_" + response.status + "_EXPECTED_" + status);
  return response;
}
async function api(path, token = admin, method = "GET", body) {
  return (await request(path, token, method, body, 200)).json();
}
async function downloadCollector(path) {
  const response = await request(path, admin, "GET", undefined, 200);
  const progress = [];
  const file = await readDownload(response, entry => progress.push(entry));
  check("COLLECTOR_PROGRESS", progress[0]?.received === 0 && progress.at(-1)?.received === file.size &&
    progress.some(entry => entry.received > 0 && entry.received < file.size) &&
    progress.every((entry, index) => entry.total === file.size && (!index || entry.received >= progress[index - 1].received)));
  return Buffer.from(await file.arrayBuffer());
}
async function enroll(expectedHash = templateHash) {
  const generated = await api("/enterprise/collectors", admin, "POST", {});
  check("GENERATED", generated.executableGenerated && !("artifact" in generated) && generated.directory === "");
  const path = "/collectors/" + generated.collectorId + "/download";
  await request(path, null, "GET", undefined, 401);
  const bytes = await downloadCollector(path);
  check("REDOWNLOAD", (await downloadCollector(path)).equals(bytes));
  const magic = Buffer.from("WCA-COLLECTOR-CONFIG-V1");
  const end = bytes.length - magic.length - 8;
  const start = end - Number(bytes.readBigUInt64LE(end));
  check("WINDOWS_TEMPLATE", bytes.subarray(-magic.length).equals(magic) && digest(bytes.subarray(0, start)) === expectedHash);
  const binding = JSON.parse(bytes.subarray(start, end));
  check("BINDING", binding.collectorId === generated.collectorId && binding.keyId === generated.keyId);
  return binding;
}
function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(Object.keys(value).sort().map(key => [key, canonical(value[key])]));
}
function signed(binding, control) {
  const blob = Buffer.from(binding.signingPublicKeyHex, "hex");
  const offset = 24 + blob.readUInt32LE(8);
  const key = createPublicKey({ format: "jwk", key: {
    kty: "RSA", e: blob.subarray(24, offset).toString("base64url"), n: blob.subarray(offset).toString("base64url"),
  } });
  const { signatureHex, ...payload } = control;
  return verify("sha256", Buffer.from(JSON.stringify(canonical(payload))),
    { key, padding: constants.RSA_PKCS1_PSS_PADDING, saltLength: 32 }, Buffer.from(signatureHex, "hex"));
}
async function heartbeat(binding) {
  const reply = await api("/collectors/" + binding.collectorId + "/heartbeat", binding.uploadToken,
    "POST", { clientVersion: version, currentConfigRevision: 0 });
  check("SIGNED_CONTROL", reply.status === "ok" && reply.config.publicKeyHex === binding.publicKeyHex &&
    reply.config.keyId === binding.keyId && signed(binding, reply.control));
  return reply.config;
}

async function checkSchedule(binding) {
  const path = "/collectors/" + binding.collectorId;
  const { config } = await api(path, admin, "PUT", {
    displayName: "Synthetic collector", enabled: true, includeMedia: true,
    dataRedaction: false, offlineExportEnabled: false, collectorLogLevel: "off",
    schedule: { mode: "interval", intervalMinutes: 20, dailyTime: "02:00" },
  });
  const queued = await api(path + "/collect", admin, "POST", {});
  const desired = await heartbeat(binding);
  check("COLLECTOR_PLAN", desired.configRevision >= config.configRevision &&
    desired.includeMedia && desired.schedule.mode === "interval" && desired.schedule.intervalMinutes === 20);
  check("MANUAL_COLLECTION", queued.queued && queued.requestId && desired.manualCollectionRequestId === queued.requestId);
  const ack = await api(path + "/heartbeat", binding.uploadToken, "POST", {
    clientVersion: version, currentConfigRevision: desired.configRevision,
    lastAppliedRevision: desired.configRevision, lastManualCollectionRequestId: queued.requestId,
  });
  check("MANUAL_ACK", !ack.config.manualCollectionRequestId && signed(binding, ack.control));
}

async function checkArchive() {
  const fixture = await readFile(join(root, "fixture-0.json"));
  const imported = await api("/imports/json", admin, "POST", fixture);
  const repeated = await api("/imports/json", admin, "POST", fixture);
  const summary = await api("/archive/summary");
  check("IMPORT_AND_DEDUP", imported.inserted === 6200 && repeated.inserted === 0 && repeated.unchanged === 6200 &&
    repeated.revised === 0 && summary.message_count === 6201 && summary.conversation_count === 125);
  const page = await api("/messages?conversation_id=R%3Aacceptance-000&sort=asc&limit=20");
  check("MESSAGE_DETAILS", page[13].quoted_message_id === page[0].stable_message_id &&
    page[11].message_type === "image" && page[14].message_type === "audio" && page[15].message_type === "file");
  const hits = await api("/search/messages?q=shared-match&media_only=true&limit=10");
  const position = await api("/messages/acceptance-00015/position?sort=asc");
  check("SEARCH_AND_LOCATE", hits.length === 1 && hits[0].stable_message_id === page[15].stable_message_id &&
    position.conversation_id === page[15].conversation_id && position.offset_in_conversation === 15);
  for (const [index, name] of [[11, "fixture.png"], [14, "fixture.silk"], [15, "fixture.txt"]]) {
    const hash = page[index].media[0].content_hash;
    const file = await request("/media/" + hash, admin, "GET", undefined, 200);
    check("MEDIA_" + page[index].message_type, Buffer.from(await file.arrayBuffer()).equals(await readFile(join(root, name))));
  }
  const supplement = Buffer.from("Synthetic supplement");
  const path = "/messages/acceptance-00016/media/0/supplement?name=synthetic-missing.txt";
  const result = await request(path, admin, "POST", supplement, 200, { "Content-Type": "application/octet-stream" });
  const { media, revision } = await result.json();
  const file = await request("/media/" + media.content_hash, admin, "GET", undefined, 200);
  check("SUPPLEMENT", revision > summary.revision && media.content_hash === digest(supplement) &&
    Buffer.from(await file.arrayBuffer()).equals(supplement));
  const started = await (await request("/archive/health-check", admin, "POST", {}, 202)).json();
  const health = await until(async () => {
    const value = await api("/archive/health");
    const record = value.latestVerification;
    return record?.taskId === started.taskId && ["completed", "failed"].includes(record.status) && value;
  });
  const report = health.latestVerification.verification;
  check("ARCHIVE_HEALTH", health.latestVerification.status === "completed" && report.databaseOk &&
    report.checkedMedia === health.verifiedMedia && report.checkedMedia > 0 && !report.missingFiles &&
    !report.damagedFiles && !report.unreadableFiles);
  for (const format of ["csv", "html", "md"]) {
    const exported = await api("/exports", admin, "POST", {
      scope: "current_conversation", conversationId: "R:acceptance-001", format,
    });
    const output = await request("/exports/" + exported.taskId + "/download", admin, "GET", undefined, 200);
    check("EXPORT_" + format, exported.messageCount === 2 &&
      digest(Buffer.from(await output.arrayBuffer())) === exported.manifestSha256);
  }
}

async function checkUpdate(binding, other) {
  const prefix = "/collectors/" + binding.collectorId;
  const oldClient = { clientVersion: "0.0.1", updateCapable: true, currentConfigRevision: 1 };
  await api(prefix + "/heartbeat", binding.uploadToken, "POST", oldClient);
  await api(prefix + "/software-update", admin, "POST", {});
  const reply = await api(prefix + "/heartbeat", binding.uploadToken, "POST", oldClient);
  const { update, signatureHex } = reply.softwareUpdate;
  check("SIGNED_UPDATE", update.version === version && update.collectorId === binding.collectorId &&
    update.sha256 === templateHash && signed(binding, { schemaVersion: "software-update.v1", update, signatureHex }));
  const path = prefix + "/software-update/" + update.requestId;
  await request(path, other.uploadToken, "GET", undefined, 401);
  const download = await request(path, binding.uploadToken, "GET", undefined, 200);
  check("UPDATE_TEMPLATE", digest(Buffer.from(await download.arrayBuffer())) === templateHash);
  await heartbeat(binding);
}

try {
  await docker("volume", "create", name);
  volume = true;
  admin = await offline(`test "$(id -u)" != 0
    umask 077
    mkdir /tmp/test
    cd /tmp/test
    head -c 32 /dev/urandom >master.key
    head -c 32 /dev/urandom >other.key
    od -An -N32 -tx1 /dev/urandom | tr -d ' \\n' >initial.token
    cat initial.token`);
  if (process.argv[3] === "--upgrade") {
    stage = "server upgrade";
    await checkServerUpgrade({ root, launch, stop, api, request, enroll, admin, check, generator, version, template, templateHash });
  }
  stage = "launch";
  await launch("/tmp/test/data");
  const page = await (await localFetch(origin, "/")).text();
  check("WEB_ASSETS", page.includes("/assets/") && !page.includes(admin));
  await request("/server-update", admin, "POST", { action: "check", url: "https://invalid.example" }, 422);
  check("UPDATER_READY", (await api("/server-update")).phase === "idle");
  await request("/archive/summary", null, "GET", undefined, 401);
  const summary = await api("/archive/summary");
  check("STANDALONE", summary.standalone && !summary.local_collection_available);
  for (const url of ["/collections/local", "/exports/local", "/exports/open-directory", "/enterprise/collectors/open-directory"]) {
    await request(url, admin, "POST", {}, url.startsWith("/exports/") ? 405 : 404);
  }
  await request("/collection-schedules", admin, "POST", {}, 405);
  stage = "enrollment";
  await api("/enterprise/config", admin, "PUT", {
    organizationName: "Synthetic acceptance", uploadUrl: origin, serverLogLevel: "off",
    collectorLogLevel: "off", dataRedaction: false,
  });
  const first = await enroll();
  await heartbeat(first);
  const rotated = await api("/enterprise/key/rotate", admin, "POST", {});
  check("ROTATED", rotated.keyId !== first.keyId);
  await heartbeat(first);
  const second = await enroll();
  stage = "schedule";
  await checkSchedule(second);
  stage = "Windows update";
  await checkUpdate(first, second);
  stage = "Windows fixtures";
  const { organizationId, keyId, publicKeyHex } = first;
  await writeFile(join(root, "enrollment.json"), JSON.stringify({ organizationId, keyId, publicKeyHex }), { flag: "wx" });
  await prepareMedia(root);
  await runChild(generator, [root]);
  const body = await readFile(join(root, "fixture-1.wca"));
  const envelope = JSON.parse(body);
  const upload = "/collector-uploads/" + randomUUID();
  const headers = {
    "X-Collector-Export-Id": envelope.export_id,
    "X-Collector-Content-Sha256": envelope.plaintext_sha256,
    "Content-Type": "application/octet-stream",
  };
  stage = "upload";
  await request(upload, first.uploadToken, "POST", body, 202, headers);
  const receipt = await until(async () => {
    const entry = await api(upload, first.uploadToken);
    return ["completed", "failed", "unknown"].includes(entry.status) && entry;
  });
  check("WINDOWS_CNG_IMPORT", receipt.status === "completed" && receipt.result.inserted === 1 &&
    receipt.contentSha256 === envelope.plaintext_sha256 && receipt.exportId === envelope.export_id);
  await request(upload, second.uploadToken, "GET", undefined, 404);
  await request(upload, admin, "GET", undefined, 403);
  check("MESSAGE_QUERY", (await api("/archive/summary")).message_count === 1);
  stage = "export";
  const settings = await api("/enterprise/config");
  if (!settings.superAdminEnabled) await request("/exports", admin, "POST", { scope: "entire_archive", format: "json" }, 403);
  // Exercise the existing gate only inside this disposable synthetic workspace.
  await api("/settings/super-admin", admin, "PUT", { enabled: true });
  const result = await api("/exports", admin, "POST", { scope: "entire_archive", format: "json" });
  const exportPath = "/exports/" + result.taskId + "/download";
  await request(exportPath, null, "GET", undefined, 401);
  await request(exportPath, first.uploadToken, "GET", undefined, 401);
  const output = Buffer.from(await (await request(exportPath, admin, "GET", undefined, 200)).arrayBuffer());
  check("EXPORT_DOWNLOAD", result.directory === "" && result.messageCount === 1 && digest(output) === result.manifestSha256);
  stage = "archive operations";
  await checkArchive();
  await api("/settings/super-admin", admin, "PUT", { enabled: false });
  await request(exportPath, admin, "GET", undefined, 403);
  stage = "restart";
  await heartbeat(second);
  const lastSeen = (await api("/collection-targets")).targets.find(t => t.targetId === second.collectorId)?.lastSeenAt;
  check("DEVICE_HEARTBEAT", Boolean(lastSeen));
  const revision = (await api("/archive/summary")).revision;
  const watch = localFetch(origin, "/api/v1/archive/updates?since=" + revision, { headers: { Authorization: "Bearer " + admin } }).catch(() => null);
  await stop();
  await watch;
  await offline("rm /tmp/test/initial.token");
  await launch("/tmp/test/data");
  const targets = (await api("/collection-targets")).targets;
  check("HEARTBEAT_FLUSH", targets.every(t => t.kind === "collector") &&
    targets.find(t => t.targetId === second.collectorId)?.lastSeenAt === lastSeen);
  const saved = await api(upload, first.uploadToken);
  check("DURABLE_RECEIPT", saved.status === "completed" && saved.result.completedAt === receipt.result.completedAt);
  await request(upload, second.uploadToken, "GET", undefined, 404);
  await request(upload, first.uploadToken, "POST", body, 409, headers);
  const history = await api("/task-history");
  check("PRIVATE_BINDING", history.records.some(r => r.kind === "collector_upload") &&
    history.records.every(r => !("upload" in r)));
  const retired = "/collectors/" + second.collectorId;
  check("REVOKE", (await api(retired + "/revoke", admin, "POST", {})).revoked);
  await request(retired + "/heartbeat", second.uploadToken, "POST", { clientVersion: version }, 401);
  await request(retired + "/download", admin, "GET", undefined, 404);
  await heartbeat(first);
  check("SETTINGS_PRESERVED", !(await api("/enterprise/config")).superAdminEnabled);
  await stop();
  stage = "offline maintenance";
  await offline(`cd /tmp/test
    if WECOM_ARCHIVE_MASTER_KEY_FILE=/tmp/test/other.key wecom-archive-server serve; then exit 1; fi
    wecom-archive-server backup /tmp/test
    set -- /tmp/test/WeComArchive-backup-*
    wecom-archive-server verify "$1"
    if WECOM_ARCHIVE_MASTER_KEY_FILE=/tmp/test/other.key wecom-archive-server verify "$1"; then exit 1; fi
    wecom-archive-server restore "$1" /tmp/test
    set -- /tmp/test/WeComArchive-restored-*/serverData
    export WECOM_ARCHIVE_SERVER_DATA="$1"
    if wecom-archive-server serve; then exit 1; fi
    wecom-archive-server activate`);
  const restored = await offline("echo /tmp/test/WeComArchive-restored-*/serverData");
  if (!/^\/tmp\/test\/WeComArchive-restored-[a-f0-9-]+\/serverData$/.test(restored)) throw fail("RESTORE_PATH");
  await launch(restored);
  check("RESTORED_ARCHIVE", (await api("/archive/summary")).message_count === 6201);
  await request(upload, first.uploadToken, "GET", undefined, 401);
  await stop();
  stage = "credential checks";
  await offline(`cd /tmp/test
    chmod 0644 master.key
    if wecom-archive-server serve; then exit 1; fi
    chmod 0600 master.key
    if WECOM_ARCHIVE_SERVER_LISTEN=0.0.0.0:9812 wecom-archive-server serve; then exit 1; fi
    if WECOM_ARCHIVE_COLLECTOR_TEMPLATE=/tmp/test/other.key wecom-archive-server serve; then exit 1; fi`);
  check("STARTUP_GUARDS", true);
  console.log("PASS LINUX_ACCEPTANCE");
} catch (error) {
  console.error("FAIL", stage, typeof error.code === "string" ? error.code : "PROCESS_OR_RESPONSE_ERROR");
  process.exitCode = 1;
} finally {
  if (container) await docker("rm", "-f", container);
  if (volume) await docker("volume", "rm", name);
  await validateRun(root);
  await rm(root, { recursive: true });
}
