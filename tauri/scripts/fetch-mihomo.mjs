#!/usr/bin/env node
/**
 * 下载并校验 mihomo 内核，写入 tauri/src-tauri/resources/vpn/，供 Tauri
 * 开发运行与安装包打包使用。
 *
 * 用法：
 *   node scripts/fetch-mihomo.mjs
 *   node scripts/fetch-mihomo.mjs --target aarch64-apple-darwin
 *   node scripts/fetch-mihomo.mjs --force
 *
 * 目标平台解析顺序：
 *   1. 命令行 --target
 *   2. 环境变量 MDGO_MIHOMO_TARGET
 *   3. Tauri 构建钩子注入的 TAURI_ENV_TARGET_TRIPLE / TAURI_TARGET_TRIPLE
 *   4. 当前运行环境
 *
 * 升级内核时同时更新 MIHOMO_VERSION 与下面各平台的
 * archiveSha256（发布压缩包）和 binarySha256（解压后的可执行文件）。
 * 校验值取自 GitHub Release 资产及下载后解压文件的实际 SHA-256。
 */

import { createHash } from 'node:crypto';
import { execFileSync, spawnSync } from 'node:child_process';
import { chmod, mkdir, readFile, rename, rm, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

const MIHOMO_VERSION = 'v1.19.36';
const RELEASE_BASE = `https://github.com/MetaCubeX/mihomo/releases/download/${MIHOMO_VERSION}`;

const PLATFORMS = {
  'x86_64-pc-windows-msvc': {
    asset: 'mihomo-windows-amd64-compatible',
    archiveExt: 'zip',
    entry: 'mihomo-windows-amd64-compatible.exe',
    binary: 'mihomo-windows-x64.exe',
    archiveSha256: 'db4f54de11ebc2e8dcfeb1fe5bee722a4cdcafe66c5f79fc652a55ad98911609',
    binarySha256: 'b52a72e207ada0074425e75e7bdf8c0cfdf30d5db507a6d9bc52acd7efa1a74b',
  },
  'aarch64-apple-darwin': {
    asset: 'mihomo-darwin-arm64',
    archiveExt: 'gz',
    binary: 'mihomo-darwin-arm64',
    archiveSha256: '49ef7ee8877093f645c1c3b233af7846411591fca2c02c95e9626ae558536acb',
    binarySha256: 'ab7097e9c93227b6f60db8640b3a5057d87e6120ccaaced8f3a4f2381569618d',
  },
  'x86_64-apple-darwin': {
    asset: 'mihomo-darwin-amd64-compatible',
    archiveExt: 'gz',
    binary: 'mihomo-darwin-amd64',
    archiveSha256: '36cd7990fe964a73fc17d0cfa7faf95e29e2d4cdfbd7c810bdb395f3e34c3f63',
    binarySha256: '4bdfa50e6260f0a72618efc580674a3d9367bc81ee3d5ebba0ed02a4c400537f',
  },
  'x86_64-unknown-linux-gnu': {
    asset: 'mihomo-linux-amd64-compatible',
    archiveExt: 'gz',
    binary: 'mihomo-linux-amd64',
    archiveSha256: 'fd5dffb1d8b3a9428fc63b42dc31c7620165cb46a76e0fe313eb1d41ef4d0f69',
    binarySha256: '9c927c23d633c486dd22badbc093a7f4d1bf95460925e37a0c85cb7fb6efc169',
  },
};

const TARGET_ALIASES = {
  'windows-x64': 'x86_64-pc-windows-msvc',
  'x86_64-pc-windows-gnu': 'x86_64-pc-windows-msvc',
  'darwin-arm64': 'aarch64-apple-darwin',
  'darwin-x64': 'x86_64-apple-darwin',
  'linux-x64': 'x86_64-unknown-linux-gnu',
};

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const RESOURCES_DIR = path.resolve(SCRIPT_DIR, '..', 'src-tauri', 'resources', 'vpn');
const GEODATA_DIR = path.join(RESOURCES_DIR, 'geodata');
const GEODATA_FILES = ['geoip.metadb', 'geosite.dat'];
const MAX_ARCHIVE_BYTES = 128 * 1024 * 1024;
const DOWNLOAD_TIMEOUT_MS = 10 * 60 * 1000;

function sha256(buffer) {
  return createHash('sha256').update(buffer).digest('hex');
}

function hostTriple() {
  const arch = process.arch === 'x64' ? 'x86_64' : process.arch === 'arm64' ? 'aarch64' : process.arch;
  if (process.platform === 'win32') return `${arch}-pc-windows-msvc`;
  if (process.platform === 'darwin') return `${arch}-apple-darwin`;
  if (process.platform === 'linux') return `${arch}-unknown-linux-gnu`;
  return `${arch}-unknown-${process.platform}`;
}

function parseArgs(argv) {
  const result = { target: '', force: false };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--force') {
      result.force = true;
    } else if (arg === '--target') {
      result.target = argv[++i] || '';
      if (!result.target) throw new Error('--target 需要一个目标三元组');
    } else if (arg.startsWith('--target=')) {
      result.target = arg.slice('--target='.length);
    } else if (arg === '--help' || arg === '-h') {
      console.log('用法: node scripts/fetch-mihomo.mjs [--target <target-triple>] [--force]');
      process.exit(0);
    } else {
      throw new Error(`未知参数: ${arg}`);
    }
  }
  return result;
}

function normalizeTarget(raw) {
  const value = String(raw || '').trim().toLowerCase();
  return TARGET_ALIASES[value] || value;
}

/** 从 ZIP 中央目录中取出指定文件（不依赖系统 unzip）。 */
function extractZipEntry(zip, entryName) {
  let eocd = -1;
  const minEocd = Math.max(0, zip.length - 22 - 0xffff);
  for (let i = zip.length - 22; i >= minEocd; i--) {
    if (zip.readUInt32LE(i) === 0x06054b50) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) throw new Error('压缩包不是有效的 ZIP（未找到中央目录）');

  const entryCount = zip.readUInt16LE(eocd + 10);
  let offset = zip.readUInt32LE(eocd + 16);
  for (let i = 0; i < entryCount; i++) {
    if (zip.readUInt32LE(offset) !== 0x02014b50) {
      throw new Error('ZIP 中央目录损坏');
    }
    const method = zip.readUInt16LE(offset + 10);
    const compressedSize = zip.readUInt32LE(offset + 20);
    const uncompressedSize = zip.readUInt32LE(offset + 24);
    const nameLength = zip.readUInt16LE(offset + 28);
    const extraLength = zip.readUInt16LE(offset + 30);
    const commentLength = zip.readUInt16LE(offset + 32);
    const localOffset = zip.readUInt32LE(offset + 42);
    const name = zip.subarray(offset + 46, offset + 46 + nameLength).toString('utf8');

    if (path.posix.basename(name) === entryName) {
      if (zip.readUInt32LE(localOffset) !== 0x04034b50) {
        throw new Error('ZIP 本地文件头损坏');
      }
      const localNameLength = zip.readUInt16LE(localOffset + 26);
      const localExtraLength = zip.readUInt16LE(localOffset + 28);
      const dataStart = localOffset + 30 + localNameLength + localExtraLength;
      const compressed = zip.subarray(dataStart, dataStart + compressedSize);
      let data;
      if (method === 0) {
        data = Buffer.from(compressed);
      } else if (method === 8) {
        data = zlib.inflateRawSync(compressed);
      } else {
        throw new Error(`ZIP 使用了不支持的压缩方式: ${method}`);
      }
      if (data.length !== uncompressedSize) {
        throw new Error(`ZIP 解压大小不符: ${entryName}`);
      }
      return data;
    }
    offset += 46 + nameLength + extraLength + commentLength;
  }
  throw new Error(`ZIP 内未找到 ${entryName}`);
}

function verifyDigest(label, actual, expected) {
  if (actual !== expected.toLowerCase()) {
    throw new Error(`${label} SHA-256 校验失败：期望 ${expected}，实际 ${actual}`);
  }
}

function normalizeProxyUrl(value) {
  let text = String(value || '').trim();
  if (!text) return '';
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(text)) text = `http://${text}`;
  try {
    const url = new URL(text);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return '';
    return url.toString().replace(/\/$/, '');
  } catch {
    return '';
  }
}

/** 读取操作系统代理设置（Node 的 fetch 不会自动使用它们）。 */
function detectSystemProxy() {
  try {
    if (process.platform === 'win32') {
      const output = execFileSync(
        'reg.exe',
        ['query', 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings'],
        { encoding: 'utf8', windowsHide: true }
      );
      if (!/ProxyEnable\s+REG_DWORD\s+0x1\b/i.test(output)) return '';
      const match = output.match(/ProxyServer\s+REG_SZ\s+([^\r\n]+)/i);
      if (!match) return '';
      const raw = match[1].trim();
      let server = raw;
      if (raw.includes('=')) {
        const entries = {};
        for (const part of raw.split(';')) {
          const index = part.indexOf('=');
          if (index > 0) {
            entries[part.slice(0, index).trim().toLowerCase()] = part.slice(index + 1).trim();
          }
        }
        // HTTPS 与 HTTP 代理分开配置时优先 HTTPS；SOCKS 代理不被此处的 Node 代理支持。
        server = entries.https || entries.http || '';
      }
      return normalizeProxyUrl(server);
    }
    if (process.platform === 'darwin') {
      const output = execFileSync('scutil', ['--proxy'], { encoding: 'utf8' });
      for (const kind of ['HTTPS', 'HTTP']) {
        if (new RegExp(`${kind}Enable\\s*:\\s*1\\b`).test(output)) {
          const host = (output.match(new RegExp(`${kind}Proxy\\s*:\\s*(\\S+)`)) || [])[1] || '';
          const port = (output.match(new RegExp(`${kind}Port\\s*:\\s*(\\d+)`)) || [])[1] || '';
          if (host && port) return normalizeProxyUrl(`${host}:${port}`);
        }
      }
    }
  } catch {
    // 读取失败时按“未设置系统代理”继续，交给 fetch 直连并输出网络错误。
  }
  return '';
}

function hasProxyEnv() {
  return ['HTTPS_PROXY', 'https_proxy', 'HTTP_PROXY', 'http_proxy', 'ALL_PROXY', 'all_proxy'].some(
    (key) => String(process.env[key] || '').trim() !== ''
  );
}

function envProxyEnabled() {
  const value = String(process.env.NODE_USE_ENV_PROXY || '').toLowerCase();
  return value === '1' || value === 'true';
}

/**
 * Node 24 的 fetch 默认不读取代理。若存在代理环境变量或 Windows/macOS 系统代理，
 * 带上 NODE_USE_ENV_PROXY=1 重新执行本脚本。
 */
function maybeReexecWithProxy(argv) {
  if (process.env.MDGO_MIHOMO_PROXY_REEXEC === '1') return;
  if (hasProxyEnv() && envProxyEnabled()) return;

  const env = { ...process.env, NODE_USE_ENV_PROXY: '1', MDGO_MIHOMO_PROXY_REEXEC: '1' };
  if (!hasProxyEnv()) {
    const proxy = detectSystemProxy();
    if (!proxy) return;
    env.HTTP_PROXY = proxy;
    env.http_proxy = proxy;
    env.HTTPS_PROXY = proxy;
    env.https_proxy = proxy;
    console.log('[mihomo] 检测到系统代理，启用代理下载内核');
  }

  const result = spawnSync(process.execPath, [fileURLToPath(import.meta.url), ...argv], {
    env,
    stdio: 'inherit',
  });
  if (result.error) throw result.error;
  process.exit(result.status === null ? 1 : result.status);
}

async function existingBinaryDigest(dest) {
  try {
    return sha256(await readFile(dest));
  } catch (error) {
    if (error && error.code === 'ENOENT') return '';
    throw error;
  }
}

async function ensureBundledGeodata() {
  for (const name of GEODATA_FILES) {
    const file = path.join(GEODATA_DIR, name);
    let info;
    try {
      info = await stat(file);
    } catch {
      info = null;
    }
    if (!info || !info.isFile() || info.size === 0) {
      throw new Error(
        `缺少内置地理数据 ${file}，请确认 tauri/src-tauri/resources/vpn/geodata/ 已随仓库提交`
      );
    }
  }
}

async function writeAtomically(dest, data) {
  await mkdir(path.dirname(dest), { recursive: true });
  const tmp = `${dest}.tmp-${process.pid}-${Date.now()}`;
  await writeFile(tmp, data);
  if (process.platform !== 'win32') await chmod(tmp, 0o755);
  try {
    await rename(tmp, dest);
  } catch (error) {
    try {
      await rm(dest, { force: true });
      await rename(tmp, dest);
    } catch {
      await rm(tmp, { force: true });
      throw error;
    }
  }
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const rawTarget =
    args.target ||
    process.env.MDGO_MIHOMO_TARGET ||
    process.env.TAURI_ENV_TARGET_TRIPLE ||
    process.env.TAURI_TARGET_TRIPLE ||
    hostTriple();
  const target = normalizeTarget(rawTarget);
  const platform = PLATFORMS[target];
  if (!platform) {
    const supported = Object.keys(PLATFORMS).join(', ');
    throw new Error(`不支持的 mihomo 目标平台: ${rawTarget}（支持: ${supported}）`);
  }
  await ensureBundledGeodata();

  const dest = path.join(RESOURCES_DIR, platform.binary);
  if (!args.force && (await existingBinaryDigest(dest)) === platform.binarySha256) {
    console.log(`[mihomo] 已就绪（${MIHOMO_VERSION}，${platform.binary}）：${dest}`);
    return;
  }

  maybeReexecWithProxy(process.argv.slice(2));

  const assetName = `${platform.asset}-${MIHOMO_VERSION}.${platform.archiveExt}`;
  const url = `${RELEASE_BASE}/${assetName}`;
  console.log(`[mihomo] 下载 ${MIHOMO_VERSION} (${target})：${url}`);
  let response;
  try {
    response = await fetch(url, {
      redirect: 'follow',
      headers: { 'user-agent': `mdgo-fetch-mihomo/${MIHOMO_VERSION}` },
      signal: AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS),
    });
  } catch (error) {
    const reason = error && error.cause ? error.cause.code || error.cause.message || error.message : error;
    throw new Error(`下载失败（${reason || error}）。请检查网络连接；如使用系统代理，请确认代理正在运行。`);
  }
  if (!response.ok) {
    throw new Error(`下载失败 HTTP ${response.status} ${response.statusText}: ${url}`);
  }
  const declaredSize = Number(response.headers.get('content-length') || 0);
  if (declaredSize > MAX_ARCHIVE_BYTES) {
    throw new Error(`mihomo 压缩包异常过大: ${declaredSize} 字节`);
  }
  const archive = Buffer.from(await response.arrayBuffer());
  if (archive.length > MAX_ARCHIVE_BYTES) {
    throw new Error(`mihomo 压缩包异常过大: ${archive.length} 字节`);
  }
  verifyDigest(`mihomo ${assetName}`, sha256(archive), platform.archiveSha256);

  let binary;
  if (platform.archiveExt === 'gz') {
    binary = zlib.gunzipSync(archive);
  } else if (platform.archiveExt === 'zip') {
    binary = extractZipEntry(archive, platform.entry);
  } else {
    throw new Error(`不支持的压缩格式: ${platform.archiveExt}`);
  }
  verifyDigest(`mihomo ${platform.binary}`, sha256(binary), platform.binarySha256);
  await writeAtomically(dest, binary);
  console.log(
    `[mihomo] 已准备 ${MIHOMO_VERSION} (${platform.binary}, ${(binary.length / 1024 / 1024).toFixed(1)} MB)：${dest}`
  );
}

main().catch((error) => {
  console.error(`[mihomo] 准备内核失败：${error && error.message ? error.message : error}`);
  process.exit(1);
});
