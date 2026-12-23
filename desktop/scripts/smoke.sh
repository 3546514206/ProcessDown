#!/usr/bin/env bash
# 端到端 HTTP 冒烟测试：stub LLM + 编译好的 desktop 二进制，覆盖静态资源、鉴权、会话、
# 生成（含流式 SSE）、重生成、PNG 导出与主要错误边界。
set -euo pipefail

cd "$(dirname "$0")/.."

STUB_PORT=3457
APP_PORT=3456
BASE="http://127.0.0.1:${APP_PORT}"

cargo build >/dev/null

cleanup() {
  [[ -n "${APP_PID:-}" ]] && kill "$APP_PID" 2>/dev/null || true
  [[ -n "${STUB_PID:-}" ]] && kill "$STUB_PID" 2>/dev/null || true
  wait 2>/dev/null || true
}
trap cleanup EXIT

python3 scripts/stub-llm.py >/dev/null 2>&1 &
STUB_PID=$!

LLM_API_BASE_URL="http://127.0.0.1:${STUB_PORT}/v1" \
LLM_API_KEY="testkey" \
LLM_MODEL="stub" \
SERVER_PORT="$APP_PORT" \
  ./target/debug/processdown --no-open >/dev/null 2>&1 &
APP_PID=$!

for _ in $(seq 1 50); do
  if curl -sf "${BASE}/api/health" >/dev/null 2>&1; then break; fi
  sleep 0.2
done
curl -sf "${BASE}/api/health" >/dev/null || { echo "服务未启动"; exit 1; }

fail() { echo "FAIL: $1"; exit 1; }
expect_code() { # expect_code <expected> <description> <curl args...>
  local expected="$1" desc="$2"; shift 2
  local code
  code=$(curl -s -o /dev/null -w '%{http_code}' "$@")
  [[ "$code" == "$expected" ]] || fail "${desc} (期望 ${expected}，实际 ${code})"
  echo "ok  ${desc}"
}

# 静态资源
curl -sf "${BASE}/" | grep -q "ProcessDown" || fail "首页静态资源"
echo "ok  首页静态资源"
curl -sf -D - -o /dev/null "${BASE}/vendor/mermaid.min.js" | grep -qi 'cache-control: public, max-age=86400' \
  || fail "vendor 缓存头"
echo "ok  vendor 缓存头"

# 边界
expect_code 415 "非 JSON Content-Type → 415" -X POST "${BASE}/api/auth/login" -H 'Content-Type: text/plain' -d 'x'
expect_code 400 "非法 JSON → 400" -X POST "${BASE}/api/auth/login" -H 'Content-Type: application/json' -d '{bad'
expect_code 401 "未登录访问受保护路由 → 401" "${BASE}/api/auth/me"
expect_code 404 "未知 API → 404" "${BASE}/api/nope"

# 注册 / 登录
USER="smoke_$RANDOM"
REG=$(curl -sf -X POST "${BASE}/api/auth/register" -H 'Content-Type: application/json' \
  -d "{\"username\":\"${USER}\",\"password\":\"secret123\"}") || fail "注册"
TOKEN=$(printf '%s' "$REG" | python3 -c 'import json,sys;print(json.load(sys.stdin)["token"])')
echo "ok  注册 ${USER}"
curl -sf "${BASE}/api/auth/me" -H "Authorization: Bearer ${TOKEN}" | grep -q "$USER" || fail "查询当前用户"
echo "ok  查询当前用户"

# 会话
SESS=$(curl -sf -X POST "${BASE}/api/session" -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' -d '{}')
SID=$(printf '%s' "$SESS" | python3 -c 'import json,sys;print(json.load(sys.stdin)["sessionId"])')
echo "ok  创建会话 ${SID}"
curl -sf -X PATCH "${BASE}/api/session/${SID}/diagram" -H "Authorization: Bearer ${TOKEN}" \
  -H 'Content-Type: application/json' -d '{"code":"flowchart TD\nA-->B"}' >/dev/null || fail "保存 diagram"
curl -sf -X POST "${BASE}/api/session/check" -H "Authorization: Bearer ${TOKEN}" \
  -H 'Content-Type: application/json' -d "{\"sessionId\":\"${SID}\"}" | grep -q 'flowchart TD' || fail "恢复会话"
echo "ok  保存/恢复 diagram"
expect_code 400 "非法 sessionId → 400" -X POST "${BASE}/api/session/check" -H "Authorization: Bearer ${TOKEN}" \
  -H 'Content-Type: application/json' -d '{"sessionId":"../etc"}'

# 生成 / 重生成 / 流式
curl -sf -X POST "${BASE}/api/generate" -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
  -d "{\"prompt\":\"用户登录流程\",\"sessionId\":\"${SID}\"}" | grep -q '"mermaid"' || fail "非流式生成"
echo "ok  非流式生成"
curl -sf "${BASE}/api/sessions" -H "Authorization: Bearer ${TOKEN}" | grep -q "$SID" || fail "会话列表"
echo "ok  会话列表"
curl -sf -X POST "${BASE}/api/regenerate" -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
  -d '{"mermaid":"flowchart TD\nA-->B","instruction":"加一个节点"}' | grep -q '"mermaid"' || fail "重生成"
echo "ok  重生成"
STREAM=$(curl -sfN -X POST "${BASE}/api/generate/stream" -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
  -d "{\"prompt\":\"用户登录流程\",\"sessionId\":\"${SID}\"}")
printf '%s' "$STREAM" | grep -q '"type":"content"' || fail "流式 content 事件"
printf '%s' "$STREAM" | grep -q '"type":"done"' || fail "流式 done 事件"
printf '%s' "$STREAM" | grep -q 'data: \[DONE\]' || fail "流式结束标记"
echo "ok  流式生成 SSE"

# 导出 PNG
PNG_OUT=$(python3 -c 'import tempfile;f=tempfile.NamedTemporaryFile(suffix=".png",delete=False);f.close();print(f.name)')
curl -sf -X POST "${BASE}/api/export/png" -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
  -d '{"svg":"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 50\"><rect width=\"100\" height=\"50\" fill=\"#1e1e36\"/><text x=\"10\" y=\"30\" font-size=\"16\">中文</text></svg>","scale":2,"bg":"dark"}' \
  -o "$PNG_OUT" || fail "PNG 导出"
python3 - "$PNG_OUT" <<'PY' || fail "PNG 文件头"
import sys
with open(sys.argv[1], "rb") as f:
    if f.read(4) != b"\x89PNG":
        raise SystemExit(1)
PY
echo "ok  PNG 导出 ($(wc -c < "$PNG_OUT" | tr -d ' ') bytes)"
rm -f "$PNG_OUT"

echo
echo "全部冒烟用例通过 ✔"
