#!/usr/bin/env bash
# macOS 自签名代码签名证书：让每次构建 / 每个版本的 designated requirement 保持不变。
#
# 为什么需要：macOS 的「麦克风 / 输入监控 / 辅助功能」授权（TCC）按签名的 designated requirement 记账。
# 只有链接器 ad-hoc 签名时它是二进制哈希（cdhash），每编一次就变，授权随之失效、要重新申请。
# 用同一张证书签名后它变成 `identifier "com.att.audio-to-text" and certificate leaf = H"<证书哈希>"`，
# 与构建内容无关，授权一次后重编、升级都保留。
#
# 证书不需要被系统信任（codesign 直接用，TCC 只比对证书哈希），所以不用改钥匙串信任设置；
# 但它不是 Apple 签发的，首次打开安装包仍要在「隐私与安全性」里放行。
#
# 用法：
#   scripts/macos-signing-cert.sh create [输出目录]   生成证书（默认 ~/.att-signing），导入登录钥匙串
#   scripts/macos-signing-cert.sh import <p12 文件>   在另一台机器导入已有证书（会询问 p12 密码）
#   scripts/macos-signing-cert.sh show                查看钥匙串里的签名身份（SHA-1）
#
# 证书一旦换掉，所有用户的授权都会再失效一次：生成后务必备份输出目录里的 p12 和密码。
# 本地 `npm run tauri:build` 会按证书名自动找到它（scripts/run-tauri.mjs）；
# CI 用 Secrets 里的 ATT_MACOS_CERT_P12_BASE64 / ATT_MACOS_CERT_PASSWORD（见 .github/workflows/release.yml）。

set -euo pipefail

# 与 scripts/run-tauri.mjs 的 MAC_SIGNING_CERT_NAME 保持一致
CERT_NAME="ATT Self-Signed Code Signing"
# 有效期 20 年：证书过期后 codesign 不能再用它签名，换证书会让授权失效
CERT_DAYS=7300
LOGIN_KEYCHAIN="${HOME}/Library/Keychains/login.keychain-db"
# 用系统自带的 LibreSSL：OpenSSL 3 默认的 p12 加密算法旧版 `security import` 读不了
OPENSSL=/usr/bin/openssl

die() {
  echo "错误：$*" >&2
  exit 1
}

[[ "$(uname -s)" == "Darwin" ]] || die "只能在 macOS 上运行"

# 打印钥匙串里该证书名对应的 SHA-1（未受信任的自签名证书也会列出）
find_identity() {
  security find-identity -p codesigning 2>/dev/null \
    | awk -v name="\"${CERT_NAME}\"" 'index($0, name) { print $2; exit }'
}

cmd_create() {
  local out_dir="${1:-${HOME}/.att-signing}"
  local existing
  existing="$(find_identity)"
  if [[ -n "${existing}" ]]; then
    die "钥匙串里已有「${CERT_NAME}」（${existing}）。重复生成会让签名身份不唯一；确实要换证书时先在「钥匙串访问」里删掉旧的"
  fi
  [[ -e "${out_dir}/att-signing.p12" ]] && die "${out_dir}/att-signing.p12 已存在，换一个输出目录或先移走它"

  mkdir -p "${out_dir}"
  chmod 700 "${out_dir}"
  local work
  work="$(mktemp -d)"
  trap 'rm -rf "${work}"' EXIT

  cat >"${work}/cert.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = ${CERT_NAME}
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
EOF

  local password
  password="$("${OPENSSL}" rand -hex 24)"
  "${OPENSSL}" req -x509 -newkey rsa:2048 -nodes -days "${CERT_DAYS}" \
    -config "${work}/cert.cnf" -keyout "${work}/key.pem" -out "${work}/cert.pem" 2>/dev/null
  "${OPENSSL}" pkcs12 -export -name "${CERT_NAME}" \
    -inkey "${work}/key.pem" -in "${work}/cert.pem" \
    -out "${out_dir}/att-signing.p12" -passout "pass:${password}"
  printf '%s' "${password}" >"${out_dir}/att-signing.password"
  chmod 600 "${out_dir}/att-signing.p12" "${out_dir}/att-signing.password"

  security import "${out_dir}/att-signing.p12" -k "${LOGIN_KEYCHAIN}" -P "${password}" -T /usr/bin/codesign >/dev/null

  echo "已生成并导入登录钥匙串：${CERT_NAME}（SHA-1 $(find_identity)）"
  echo
  echo "请备份这两个文件（丢了只能换证书，所有用户要重新授权一次）："
  echo "  ${out_dir}/att-signing.p12"
  echo "  ${out_dir}/att-signing.password"
  echo
  echo "给 GitHub Actions 配置 Secrets（在仓库目录执行）："
  echo "  base64 -i \"${out_dir}/att-signing.p12\" | gh secret set ATT_MACOS_CERT_P12_BASE64"
  echo "  gh secret set ATT_MACOS_CERT_PASSWORD < \"${out_dir}/att-signing.password\""
  echo
  echo "首次用它签名时 macOS 可能弹窗询问 codesign 能否使用该密钥，选「始终允许」。"
}

cmd_import() {
  local p12="${1:-}"
  [[ -f "${p12}" ]] || die "用法：$0 import <p12 文件>"
  local existing
  existing="$(find_identity)"
  [[ -n "${existing}" ]] && die "钥匙串里已有「${CERT_NAME}」（${existing}），无需重复导入"
  local password
  read -r -s -p "p12 密码：" password
  echo
  security import "${p12}" -k "${LOGIN_KEYCHAIN}" -P "${password}" -T /usr/bin/codesign >/dev/null
  echo "已导入：${CERT_NAME}（SHA-1 $(find_identity)）"
}

cmd_show() {
  local hash
  hash="$(find_identity)"
  if [[ -z "${hash}" ]]; then
    echo "钥匙串里没有「${CERT_NAME}」，先执行：$0 create"
    exit 1
  fi
  echo "${CERT_NAME}  SHA-1 ${hash}"
}

case "${1:-}" in
  create) shift; cmd_create "$@" ;;
  import) shift; cmd_import "$@" ;;
  show) cmd_show ;;
  *)
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
    exit 1
    ;;
esac
