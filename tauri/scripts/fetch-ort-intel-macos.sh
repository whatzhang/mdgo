#!/usr/bin/env bash
# 为 Intel macOS（x86_64）准备微软官方 ONNX Runtime 1.23.2 CPU 动态库。
#
# 为什么需要单独下载：
# - ort-sys 2.0.0-rc.11 起已移除 x86_64-apple-darwin 的预编译包；
# - 微软官方最后一个支持 Intel macOS 的发布是 1.23.2（API 23，仅 CPU）；
# - 它只提供 dylib，所以 Intel 目标改用 ort 的 load-dynamic，并只把该 dylib
#   打进 Intel DMG。Windows / Apple Silicon 构建不会执行本脚本，也不会包含它。
set -euo pipefail

ORT_VERSION="1.23.2"
ORT_ARCHIVE="onnxruntime-osx-x86_64-${ORT_VERSION}.tgz"
ORT_URL="https://github.com/microsoft/onnxruntime/releases/download/v${ORT_VERSION}/${ORT_ARCHIVE}"
ORT_ARCHIVE_SHA256="d10359e16347b57d9959f7e80a225a5b4a66ed7d7e007274a15cae86836485a6"
ORT_DYLIB_SHA256="8c9c78de65ea3786f987c0d980e9c1b13a3a5fbc6b3e2965ba05b450e6e4c054"

SCRIPT_DIR="$(dirname -- "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(cd -- "$SCRIPT_DIR" && pwd)"
TAURI_DIR="$(cd -- "$SCRIPT_DIR/.." && pwd)"
DEST_DIR="$TAURI_DIR/src-tauri/resources/onnxruntime"
DEST_DYLIB="$DEST_DIR/libonnxruntime.dylib"

sha256_of() {
  shasum -a 256 "$1" | awk '{print $1}' | tr '[:upper:]' '[:lower:]'
}

if [[ -f "$DEST_DYLIB" && -f "$DEST_DIR/LICENSE" && -f "$DEST_DIR/ThirdPartyNotices.txt" && -f "$DEST_DIR/VERSION.txt" ]]; then
  if [[ "$(sha256_of "$DEST_DYLIB")" == "$ORT_DYLIB_SHA256" ]]; then
    echo "[ort-intel] 已存在校验通过的 ORT ${ORT_VERSION} CPU 运行时，跳过下载"
    exit 0
  fi
  echo "[ort-intel] 已存在的动态库校验不匹配，重新下载官方包" >&2
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mdgo-ort-intel.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

ARCHIVE_PATH="$TMP_DIR/$ORT_ARCHIVE"
echo "[ort-intel] 下载官方 ONNX Runtime ${ORT_VERSION} (osx-x86_64)…"
curl --fail --silent --show-error --location --retry 3 --retry-delay 2 \
  --output "$ARCHIVE_PATH" "$ORT_URL"

ACTUAL_ARCHIVE_SHA256="$(sha256_of "$ARCHIVE_PATH")"
if [[ "$ACTUAL_ARCHIVE_SHA256" != "$ORT_ARCHIVE_SHA256" ]]; then
  echo "[ort-intel] 下载包 SHA256 不匹配：$ACTUAL_ARCHIVE_SHA256" >&2
  exit 1
fi

ORT_ROOT="$TMP_DIR/onnxruntime-osx-x86_64-${ORT_VERSION}"
SOURCE_DYLIB="$ORT_ROOT/lib/libonnxruntime.${ORT_VERSION}.dylib"
# 只解压需要的三个普通文件，避免解压/跟随 dylib 的版本符号链接。
tar -xzf "$ARCHIVE_PATH" -C "$TMP_DIR" \
  "./onnxruntime-osx-x86_64-${ORT_VERSION}/lib/libonnxruntime.${ORT_VERSION}.dylib" \
  "./onnxruntime-osx-x86_64-${ORT_VERSION}/LICENSE" \
  "./onnxruntime-osx-x86_64-${ORT_VERSION}/ThirdPartyNotices.txt"

ACTUAL_DYLIB_SHA256="$(sha256_of "$SOURCE_DYLIB")"
if [[ "$ACTUAL_DYLIB_SHA256" != "$ORT_DYLIB_SHA256" ]]; then
  echo "[ort-intel] 解包后的动态库 SHA256 不匹配：$ACTUAL_DYLIB_SHA256" >&2
  exit 1
fi

mkdir -p "$DEST_DIR"
install -m 0644 "$SOURCE_DYLIB" "$DEST_DYLIB"
install -m 0644 "$ORT_ROOT/LICENSE" "$DEST_DIR/LICENSE"
install -m 0644 "$ORT_ROOT/ThirdPartyNotices.txt" "$DEST_DIR/ThirdPartyNotices.txt"
printf 'ONNX Runtime %s (osx-x86_64, CPU, ORT API 23)\nSource: %s\n' \
  "$ORT_VERSION" "$ORT_URL" > "$DEST_DIR/VERSION.txt"

echo "[ort-intel] CPU 运行时已准备：$DEST_DYLIB"
