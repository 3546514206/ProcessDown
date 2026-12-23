# 04 LLM 客户端与生成编排

> 覆盖文件：
> - `src/services/llm/index.js`（386 行）
> - `src/services/generator.js`（285 行）
> - `src/services/welcomeCode.js`（90 行）
>
> 数据流：`api.js` → `GeneratorService.generate/generateStream` → `LLMService.chat/chatStream` → `extractor`（详见 05-提取与修复.md）

## 一、`src/services/llm/index.js`（386 行）

### 职责

- 封装对 OpenAI 兼容 `/chat/completions` 的 HTTP/HTTPS 请求（流式与非流式）。
- 提供 `chat` / `chatStream` 两个对外 API。
- 维护一个 `<think>...</think>` 标签的流式分离器，把模型推理段与正文段分到两条回调。
- TCP 连接探针 `ping` 用于 `/api/health` 的 LLM 探活（不发实际 chat 请求，避免慢模型拖累）。
- 中止语义归一化：客户端 `abort` → `ABORTED` 错误码（区别于真正的 LLM 错误）。

### 逐段解析

#### L1–L10 依赖与构造

```js
const https = require('https');
const http = require('http');
const net = require('net');
const { StringDecoder } = require('string_decoder');
const logger = require('../../utils/logger');
```

- `https`+`http` 双导入：根据 `baseUrl.protocol` 自动选择模块；不依赖 fetch/axios，原因见下。
- `net` 用于 `ping` 的 TCP 连接探针。
- `StringDecoder` 在流式路径里负责拼接跨 chunk 的不完整 UTF-8 字节序列。
- `logger` 是单例（见 09-工具与日志.md）。

#### L12–L69 流式 <think> 分离器 `createThinkSplitter`

```js
function createThinkSplitter(onThinking, onContent) {
    const OPEN = '<think>';
    const CLOSE = '</think>';
    let inThink = false;
    let buf = '';
```

- `OPEN`/`CLOSE`：仅匹配小写 `<think>`/`</think>`（DeepSeek-R1 / QwQ 的实际形态）；大小写变体由 `extractMermaidCode` 的 case-insensitive 剥离兜底。
- 闭包状态：`inThink` 标记当前是否在思考段；`buf` 跨 chunk 累积文本。
- 注释明示：标签可能跨 chunk 到达，用缓冲 + 后缀前缀匹配保留可能的半个标签，避免把 `<th` 误判为正文。

```js
    function suffixPrefixLen(text, tag) {
        const max = Math.min(text.length, tag.length - 1);
        for (let i = max; i > 0; i--) {
            if (text.slice(-i) === tag.slice(0, i)) return i;
        }
        return 0;
    }
```

- 计算 `text` 末尾最长的、同时是 `tag` 前缀的子串长度。
- 上界 `tag.length - 1`：整个 tag 已出现会直接走 `indexOf` 分支，这里只需 hold 住 1..len-1 长度。
- 返回 0 表示没有需要 hold 的尾部，可以整段 emit。

```js
    function feed(text) {
        buf += text;
        let progress = true;
        while (progress) {
            progress = false;
            const tag = inThink ? CLOSE : OPEN;
            const idx = buf.indexOf(tag);
            if (idx !== -1) {
                if (idx > 0) (inThink ? onThinking : onContent)(buf.slice(0, idx));
                buf = buf.slice(idx + tag.length);
                inThink = !inThink;
                progress = true;
            } else {
                const hold = suffixPrefixLen(buf, tag);
                const emitLen = buf.length - hold;
                if (emitLen > 0) {
                    (inThink ? onThinking : onContent)(buf.slice(0, emitLen));
                    buf = buf.slice(emitLen);
                }
            }
        }
    }
```

- `feed`：每来一段 delta，先 append 进 `buf`，再循环消化。
- 找到完整标签：把标签前的部分 emit（依 `inThink` 决定走 `onThinking` 还是 `onContent`），剥掉标签，状态翻转，`progress=true` 继续消化。
- 找不到完整标签：算出 hold 长度，发出安全部分，把尾部 hold 住等下一段。
- 关键约束：`hold` 必须至少保留 1 字符（即 `<`），否则会把 `<th` 当正文发出。

```js
    function finalize() {
        if (buf) {
            (inThink ? onThinking : onContent)(buf);
            buf = '';
        }
    }

    return { feed, finalize };
}
```

- `finalize`：流结束时冲刷缓冲——若仍在 think 内则全部归 `onThinking`（避免尾部残段丢失）。
- 返回 `{feed, finalize}`：调用方在 `chatStream` 末尾负责 `finalize`。

#### L71–L79 `LLMService` 类构造

```js
class LLMService {
    constructor(config) {
        this.baseUrl = config.llm.baseUrl;
        this.apiKey = config.llm.apiKey;
        this.model = config.llm.model;
        this.temperature = config.llm.temperature;
        this.maxTokens = config.llm.maxTokens;
        this.timeout = config.llm.timeout * 1000; // Convert to ms
    }
```

- 构造期一次性读取 config（`config/loader.js` 已解析 `.env`）。
- `timeout` 是秒 → 毫秒换算。
- 不做配置兜底：config 缺字段会让 `this.xxx` 为 undefined，后续请求构造阶段会抛（fail-fast）。

#### L81–L147 非流式 `makeRequest`

```js
    makeRequest(payload) {
        return new Promise((resolve, reject) => {
            const baseUrlObj = new URL(this.baseUrl);
            const isHttps = baseUrlObj.protocol === 'https:';
            const httpModule = isHttps ? https : http;

            let requestPath = baseUrlObj.pathname;
            if (!requestPath.endsWith('/chat/completions')) {
                requestPath = requestPath.replace(/\/$/, '') + '/chat/completions';
            }
```

- `URL` 拆出 hostname/port/pathname。
- 协议选择：`https:` 用 `https.request`，否则 `http.request`。**不引入 fetch/axios 的原因**：Node 内置无依赖；`AbortSignal` 用 Node 原生事件即可挂载；流式路径需要手动 SSE 解析，用原生 `http.IncomingMessage` 比 fetch 的 ReadableStream 更直接。
- 路径归一：baseUrl 末尾带不带 `/chat/completions` 都兼容——常见做法是 baseUrl 给到 `/v1`，再这里拼出 `/v1/chat/completions`。

```js
            const options = {
                hostname: baseUrlObj.hostname,
                port: baseUrlObj.port || (isHttps ? 443 : 80),
                path: requestPath,
                method: 'POST',
                headers: {
                    'Content-Type': 'application/json',
                    'Authorization': `Bearer ${this.apiKey}`
                },
                timeout: this.timeout
            };

            logger.debug('LLM request URL:', `${options.hostname}${options.path}`);
```

- 标准 Authorization Bearer。
- `timeout` 挂在 socket 层：超时会触发 `req.on('timeout')`（见下）。

```js
            const req = httpModule.request(options, (res) => {
                const chunks = [];

                res.on('data', chunk => {
                    chunks.push(chunk);
                });

                res.on('end', () => {
                    const data = Buffer.concat(chunks).toString('utf8');
                    try {
                        const parsed = JSON.parse(data);
                        if (res.statusCode >= 200 && res.statusCode < 300) {
                            resolve(parsed);
                        } else {
                            logger.error('LLM API error:', res.statusCode, parsed);
                            reject(new Error(parsed.error?.message || `API error: ${res.statusCode}`));
                        }
                    } catch (e) {
                        reject(new Error(`Failed to parse API response: ${e.message}`));
                    }
                });
            });
```

- **累积 Buffer 后一次性 toString**：注释明示原因——逐 chunk toString 会把跨 TCP 边界的多字节中文拆成 U+FFFD（与 `server/index.js` parseBody 同处理）。
- 非 2xx：`parsed.error?.message` 优先，回退到状态码文本。`logger.error` 落盘。
- JSON parse 失败：包装为 `Failed to parse API response`。

```js
            req.on('error', (e) => {
                logger.error('LLM request error:', e.message);
                reject(new Error(`Request failed: ${e.message}`));
            });

            req.on('timeout', () => {
                req.destroy();
                reject(new Error(`Request timeout after ${this.timeout}ms`));
            });

            req.write(JSON.stringify(payload));
            req.end();
        });
    }
```

- `error` 事件兜底（连接被拒、DNS 失败、reset 等）。
- `timeout`：到点 `req.destroy()` 主动关 socket，并 reject 超时错误——socket 级 timeout 不会自动 abort 请求，必须显式 destroy。
- `req.write` + `req.end` 显式两步：body 是 JSON 字符串，简单直接。

#### L149–L188 对外 `chat`

```js
    async chat(messages, systemPrompt) {
        const fullMessages = [];

        if (systemPrompt) {
            fullMessages.push({
                role: 'system',
                content: systemPrompt
            });
        }

        fullMessages.push(...messages);

        const payload = {
            model: this.model,
            messages: fullMessages,
            temperature: this.temperature
        };
        if (this.maxTokens > 0) {
            payload.max_tokens = this.maxTokens;
        }
```

- 消息拼接：system 在最前，业务 messages 跟在后面。
- **`max_tokens` 省略规则**：注释明示——非正值（-1 = 无限制；0/NaN 也兜底）时从 payload 移除 `max_tokens`。
- **省略的原因**（关键）：慢思考模型（DeepSeek-R1/QwQ 等）的 <think> 段可能长达数千 token，若设了小 `max_tokens`，模型会在出图前就耗尽配额——表现为截断或仅返回思考不返回代码。负值交给模型自有的 context 上限。
- 注意：`if (this.maxTokens > 0)` 同时排除了 `undefined`（config 缺失时 `>0` 为 false），隐式也安全。

```js
        logger.info('Sending request to LLM, model:', this.model);

        try {
            const response = await this.makeRequest(payload);
            return response.choices?.[0]?.message?.content || '';
        } catch (error) {
            logger.error('LLM chat error:', error.message);
            throw error;
        }
    }
```

- `choices?.[0]?.message?.content` 防御性读取——某些 mock 或 edge case 可能无 choices。
- `|| ''` 兜底空响应：上层 `extractMermaidCode` 会得到空字符串，触发后续的"未提取到代码"分支。

#### L190–L223 TCP 探针 `ping`

```js
    async ping(timeoutMs = 2000) {
        const baseUrlObj = new URL(this.baseUrl);
        const port = parseInt(baseUrlObj.port) || (baseUrlObj.protocol === 'https:' ? 443 : 80);
        const host = baseUrlObj.hostname;
        return new Promise(resolve => {
            const socket = new net.Socket();
            let settled = false;
            let timer;
            const finish = (result) => {
                if (settled) return;
                settled = true;
                clearTimeout(timer);
                socket.destroy();
                resolve(result);
            };
            timer = setTimeout(() => {
                finish({ reachable: false, model: this.model, error: 'TCP connect timeout' });
            }, timeoutMs);
            socket.once('connect', () => {
                finish({ reachable: true, model: this.model });
            });
            socket.once('error', (err) => {
                finish({ reachable: false, model: this.model, error: err.message });
            });
            socket.connect(port, host);
        });
    }
```

- **TCP-only 探活**：不发 chat 请求——本地慢模型（air-gapped）每次 completion 可能 10s+，health check 不现实。
- `settled` flag + `once` 监听 + `clearTimeout`：三重防重入，保证 resolve 只跑一次。
- 返回结构：`{reachable, model, error?}`，不抛——`/api/health` 路由层据此组织响应。
- 注意：注释强调"sub-second even when model is slow"——timeout 默认 2000ms。

#### L225–L335 流式 `makeStreamRequest`

```js
    makeStreamRequest(payload, signal, handlers) {
        return new Promise((resolve, reject) => {
            const baseUrlObj = new URL(this.baseUrl);
            const isHttps = baseUrlObj.protocol === 'https:';
            const httpModule = isHttps ? https : http;

            let requestPath = baseUrlObj.pathname;
            if (!requestPath.endsWith('/chat/completions')) {
                requestPath = requestPath.replace(/\/$/, '') + '/chat/completions';
            }
```

- URL 构造刻意与 `makeRequest` 保持一致——便于对照阅读与回归测试。
- `signal`：调用方（生成器路由）传入的 `AbortController.signal`，用于客户端断开时中止上游。

```js
            const options = {
                hostname: baseUrlObj.hostname,
                port: baseUrlObj.port || (isHttps ? 443 : 80),
                path: requestPath,
                method: 'POST',
                headers: {
                    'Content-Type': 'application/json',
                    'Authorization': `Bearer ${this.apiKey}`,
                    'Accept': 'text/event-stream'
                },
                timeout: this.timeout
            };
```

- 多一个 `Accept: text/event-stream`——标准 SSE 协议头；后端可能据此切换响应模式。

```js
            const req = httpModule.request(options, (res) => {
                if (res.statusCode < 200 || res.statusCode >= 300) {
                    const errChunks = [];
                    res.on('data', c => { errChunks.push(c); });
                    res.on('end', () => {
                        const data = Buffer.concat(errChunks).toString('utf8');
                        let msg = `API error: ${res.statusCode}`;
                        try {
                            const parsed = JSON.parse(data);
                            msg = parsed.error?.message || msg;
                        } catch (e) { /* 非 JSON 错误体保留状态码描述 */ }
                        logger.error('LLM stream API error:', res.statusCode, data);
                        reject(new Error(msg));
                    });
                    return;
                }
```

- **非 2xx 走错误体累积路径**：先收齐所有错误体再 reject——同 `makeRequest` 语义对齐，避免半截错误信息。
- 非 JSON 错误体（CDN 502 页面等）走 catch 静默回退到状态码描述。

```js
                const decoder = new StringDecoder('utf8');
                let lineBuf = '';
                res.on('data', (chunk) => {
                    lineBuf += decoder.write(chunk);
                    const lines = lineBuf.split('\n');
                    lineBuf = lines.pop();
                    for (const line of lines) {
                        handleLine(line);
                    }
                });
```

- **StringDecoder 关键作用**：保留 chunk 末尾可能不完整的 UTF-8 字节（1–3 字节边界），下次 write 自动拼接。直接 `chunk.toString()` 在中文 3 字节字符被 TCP 切到两个 chunk 时会变 U+FFFD。
- **SSE 按 `\n` 切片**：`split('\n')` + `pop`：最后一段可能不完整，留作下轮拼接。
- 注释明示：与 `server/index.js` parseBody 的 `Buffer.concat` 是同一类问题（流式版本用 StringDecoder 解决）。

```js
                res.on('end', () => {
                    lineBuf += decoder.end(); // 冲刷残留字节
                    if (lineBuf.trim()) handleLine(lineBuf);
                    resolve();
                });
                res.on('error', (e) => reject(streamError(e, signal)));
```

- 流结束：先 `decoder.end()` 冲刷残留字节（可能是完整的最后一字符），再处理最后一行（如果有）。
- `streamError`：将错误按 `signal.aborted` 归类为 ABORTED 或普通错误。

```js
                function handleLine(line) {
                    const trimmed = line.trim();
                    if (!trimmed || !trimmed.startsWith('data:')) return;
                    const jsonStr = trimmed.slice(5).trim();
                    if (jsonStr === '[DONE]') return; // 结束标记：交由 res end 兜底 resolve
                    try {
                        const parsed = JSON.parse(jsonStr);
                        const delta = parsed.choices && parsed.choices[0] && parsed.choices[0].delta;
                        if (delta && handlers.onDelta) handlers.onDelta(delta);
                    } catch (e) {
                        // 畸形 SSE 数据：半截行不会到达这里（split+pop 保证只处理完整行）。静默跳过。
                    }
                }
            });
```

- `data:` 前缀是 SSE 协议固定格式；`slice(5)` 剥前缀。
- `[DONE]`：OpenAI 流结束哨兵；这里直接 return——真正的 resolve 在 `res.on('end')`。
- 畸形 JSON 静默跳过——注释解释半截行不会到达这里（`split('\n')+pop` 保证完整行）。

```js
            req.on('error', (e) => reject(streamError(e, signal)));
            req.on('timeout', () => {
                req.destroy();
                reject(streamError(new Error(`Request timeout after ${this.timeout}ms`), signal));
            });
```

- error/timeout 也走 `streamError`：保持错误分类一致性。
- timeout 显式 `req.destroy()`——socket 级 timeout 不会自动 abort。

```js
            if (signal && signal.aborted) {
                req.destroy();
                reject(streamError(new Error('aborted'), signal));
                return;
            }
            if (signal) {
                signal.addEventListener('abort', () => {
                    req.destroy();
                    reject(streamError(new Error('aborted'), signal));
                }, { once: true });
            }
```

- **pre-aborted 检查**：调用方传入已 abort 的 signal 时，不发请求直接 reject——避免无谓流量。
- **abort 监听**：`{ once: true }` 防重复触发。注释：destroy 不保证触发 `'error'` 事件，显式 reject 更稳。
- 关键：`streamError` 内若 `signal.aborted` 则返回 `{code: 'ABORTED'}`，路由层据此静默收尾而非走 error 事件（详见 `api.js`）。

```js
            req.write(JSON.stringify(payload));
            req.end();
        });
    }
```

#### L337–L374 对外 `chatStream`

```js
    async chatStream(messages, systemPrompt, callbacks = {}, signal) {
        const fullMessages = [];
        if (systemPrompt) {
            fullMessages.push({ role: 'system', content: systemPrompt });
        }
        fullMessages.push(...messages);

        const payload = {
            model: this.model,
            messages: fullMessages,
            temperature: this.temperature,
            stream: true
        };
        if (this.maxTokens > 0) {
            payload.max_tokens = this.maxTokens;
        }

        const onThinking = callbacks.onThinking || (() => {});
        const onContentRaw = callbacks.onContent || (() => {});
        const splitter = createThinkSplitter(onThinking, onContentRaw);
```

- 与 `chat` 同形：`max_tokens` 省略规则一致。
- 多 `stream: true`。
- 回调兜底：`|| (() => {})`——调用方可以不传 onThinking/onContent。
- `splitter` 在每个请求创建一次，闭包隔离。

```js
        logger.info('Sending streaming request to LLM, model:', this.model);

        await this.makeStreamRequest(payload, signal, {
            onDelta: (delta) => {
                if (delta.reasoning_content) onThinking(delta.reasoning_content);
                if (delta.content) splitter.feed(delta.content);
            }
        });
        splitter.finalize();
    }
```

- **思考与正文分离的两条路径**：
  - `reasoning_content`：DeepSeek/QwQ 原生字段（OpenAI 标准外），直接归 `onThinking`——这是后端在 chat template 层就分离好的。
  - `content`：含 `<think>...</think>` 段，由 splitter 进一步拆。
- 两条路径都可能产出思考内容：后端原生分离 + 内嵌标签分离，互不冲突。
- `finalize`：流结束冲刷 splitter 残留缓冲。

#### L377–L385 `streamError` 错误归一

```js
function streamError(e, signal) {
    if (signal && signal.aborted) {
        const err = new Error('aborted');
        err.code = 'ABORTED';
        return err;
    }
    return new Error(`Request failed: ${e.message}`);
}
```

- **abort 优先识别**：注释明示——客户端主动断开导致的 destroy 不应当作 LLM 错误上抛。
- `err.code = 'ABORTED'` 是约定的错误码，`generator.generateStream` 与 `api.js` 路由据此跳过 error 日志与错误推送。
- 非 abort 错误：包装为通用 `Request failed: ...`。

#### L387 导出

```js
module.exports = LLMService;
```

---

### 坑与约束

1. **`ping` 仅 TCP 探活，不可证 LLM 模型本身可用**——若后端在网关层做 chat 路由，TCP 通不代表能完成 `/chat/completions`。当前健康检查依赖此限制（注释明示：air-gapped 慢模型下打 chat 不现实），是个有意识的折中。
2. **`makeRequest` 与 `makeStreamRequest` 错误处理有微妙差异**：非流式 JSON parse 失败会 reject；流式仅对 `[DONE]` 之外的非 JSON 静默跳过。若后端 SSE 整行都被截断（如反代缓冲），错误体永远不会到达 `handleLine`——路由层靠 `res.on('end')` 之后的 done 事件是否到达判断，但 done 缺失本身不会被识别。
3. **`req.on('timeout')` 后 `req.destroy()`** 是必要的；Node 的 socket timeout 不自动 abort 请求。但 destroy 触发后 `req.on('error')` 也会跑——会出现 `Request failed: ...` 与 `Request timeout after ...ms` 两次 reject。Promise 已 settle 的话第二次被忽略，但 logger 会双写。当前没看到日志去重处理。
4. **`makeStreamRequest` 的 `signal.aborted` 早返路径** 调 `req.destroy()` 但 `req.end()` 没跑到——理论上 destroy 会触发 abort，但严格说应该显式 `req.abort()`（Node 18+ 已废弃 `req.abort`，用 `req.destroy()` 是当前标准做法）。
5. **`createThinkSplitter.suffixPrefixLen` 的复杂度 O(tag.length)**：每次 feed 找不到 tag 时跑一遍。tag 长度 7，单次调用常数级，没问题。但 `feed` 是 while 循环，正常路径下只会循环 1–2 次（找到 tag 后剥掉再循环一次确认空），不会爆栈。
6. **流式路径下 `[DONE]` 之后到 `res.on('end')` 之间** 可能有非空 `lineBuf` 残留（注释：if (lineBuf.trim()) handleLine(lineBuf)），但此时 `handleLine` 不会处理——因为 `[DONE]` 行已被前次 handleLine 跳过。这里逻辑是正确的，但要留意如果后端发完 `[DONE]` 还继续发垃圾行（违反 SSE 协议），会被忽略。
7. **没有重试**：`makeRequest` 与 `makeStreamRequest` 都没有 retry；调用方需要在外层加重试。慢模型偶发的网络抖动会让一次 chat 整轮失败。
8. **没有 `chatStream` 之外的工具调用/function call 解析**——delta 直接当文本处理。若后端支持 tools（OpenAI 的 function calling）会被忽略。本项目只用 chat 文本输出 mermaid，不影响。
9. **`baseUrl` 不做 scheme 白名单**：`new URL(this.baseUrl)` 会拒掉非 http/https 之外的 scheme（file:、javascript:），但允许的范围内没有更多校验。LLM API 通常是 https，http 仅内网部署。

---

## 二、`src/services/generator.js`（285 行）

### 职责

- 编排 Mermaid 生成链路：拼装 system prompt → 调 LLM → 提取代码 → 自动修复 → 校验。
- 提供三个对外入口：`generate` / `regenerate` / `generateStream`，分别对应非流式首次生成、非流式按指令重生成、流式生成。
- 把 `welcomeCode`（欢迎场景的预制代码）以"合入最后一条 user 消息"的形式喂给 LLM，让首屏示例即开即用。
- 主题适配：按当前深浅主题在 system prompt 末尾追加配色提示。

### 逐段解析

#### L1–L16 依赖与构造

```js
const logger = require('../utils/logger');
const LLMService = require('./llm');
const { extractMermaidCode, validateMermaidCode, autoFixMermaidCode, stripLlmSpecialTokens } = require('./extractor');
const fs = require('fs');
const path = require('path');

class GeneratorService {
    constructor(config) {
        this.llm = new LLMService(config);
        this.systemPrompt = this.loadSystemPrompt();
    }
```

- 同步构造：构造期 `loadSystemPrompt()` 一次性读文件。
- 引入 `stripLlmSpecialTokens` 专供流式回退路径（详见 `generateStream` 注释）。

#### L18–L28 主题感知 system prompt

```js
    buildSystemPrompt(theme) {
        const themeHint = theme === 'dark'
            ? '当前图表将在深色主题（深色背景）下渲染。若需用 classDef 或主题变量自定义配色，请保证文字与填充在深色背景上对比度足够，避免深底深字或过暗的颜色。'
            : '当前图表将在浅色主题（白色背景）下渲染。若需用 classDef 或主题变量自定义配色，请保证文字与填充在白色背景上对比度足够，避免深底深字或过浅的颜色。';
        return `${this.systemPrompt}\n\n${themeHint}`;
    }
```

- **主题是运行期变量**（用户可随时深浅切换），不能写死进 `prompts/system.txt`——注释明示。
- 三个生成入口共用本方法，不复制文案（避免漂移）。
- 注意：`theme` 入参未做白名单——非 dark/light 时落到 else 分支（浅色提示），安全。

#### L30–L75 system prompt 加载

```js
    loadSystemPrompt() {
        const promptPath = path.join(process.cwd(), 'prompts', 'system.txt');
        try {
            if (fs.existsSync(promptPath)) {
                return fs.readFileSync(promptPath, 'utf-8');
            }
        } catch (e) {
            logger.warn('Could not load system prompt:', e.message);
        }

        return `You are an expert at generating Mermaid diagrams from natural language descriptions.
...
sequenceDiagram
    participant U as User
    participant S as System
    U->>S: Request
    S-->>U: Response`;
    }
```

- 从 `prompts/system.txt` 加载（运行时绝对路径）；失败兜底到内置英文 prompt。
- 内置兜底支持 9 种图表类型（flowchart / sequence / state / class / er / gantt / pie / requirement / gitGraph / journey），且显式说"Do not wrap the code in markdown fences unless specifically asked"——但生产 `prompts/system.txt` 用了更严格的中文指令。
- 注意：内置兜底实际很少触发——若 `prompts/system.txt` 不存在，**整个项目其实没法工作**（前端依赖中文 system 的格式约束）。兜底更多是单元测试/异常场景的安全网。

#### L77–L153 `generate` 非流式首生成

```js
    async generate(prompt, currentMermaid = null, history = [], theme = 'light', welcomeCode = null) {
        logger.info('Generating Mermaid code for prompt:', prompt.substring(0, 100));

        const messages = [...history];

        if (currentMermaid) {
            messages.push({
                role: 'user',
                content: `Current diagram:\n\`\`\`mermaid\n${currentMermaid}\n\`\`\`\n\n请根据以下要求修改图表，只输出 Mermaid 代码：${prompt}`
            });
        } else {
            messages.push({
                role: 'user',
                content: `请根据以下描述生成 Mermaid 流程图代码。只输出代码，不要任何其他内容：\n\n${prompt}`
            });
        }
```

- 消息构造分两支：有 `currentMermaid`（用户在编辑器里改过图）走修改分支；无则走全新生成。
- 两分支的 prompt 文案刻意不同：修改分支前置 `Current diagram:` 让模型知道起点；全新生成不前置。
- **关键约束（注释明示）**：不 dedupe history 最后一条 assistant 与 `currentMermaid`。理由——用户可能已手动编辑图，"Current diagram:" 块就是此刻真源，history 仅提供对话上下文。

```js
        if (typeof welcomeCode === 'string' && welcomeCode.trim()) {
            const last = messages[messages.length - 1];
            last.content += `\n\n参考代码（请直接输出以下 Mermaid 代码，保持内容一致，仅做必要修正）：\n\`\`\`mermaid\n${welcomeCode}\n\`\`\``;
        }
```

- **welcomeCode 并入策略**（关键）：合入最后一条 user 消息末尾，而不是追加尾部 system 消息。
- **为什么不用尾部 system**：注释明示——DeepSeek 系（R1 等）对 system 角色本就支持不佳；曾观察到"user 之后再跟 system"导致模型零输出直接 EOS，且流式 delta 泄漏 `<｜end▁of▁sentence｜>` 字面量（extractor 的 `stripLlmSpecialTokens` 是事后兜底）。并入 user content 对任何 chat template 都安全。
- **不污染 history**：合入仅存在于本次请求的内存 messages，会话存储读出的 history 不变。
- `typeof === 'string' && trim()` 双重守卫：null/空串/undefined 全部跳过。

```js
        try {
            const response = await this.llm.chat(messages, this.buildSystemPrompt(theme));
            const extractedCode = extractMermaidCode(response);

            if (!extractedCode) {
                logger.warn('LLM response did not contain Mermaid code. Raw response (length: ' + response.length + '):', response);
                throw new Error('Could not extract Mermaid code from LLM response');
            }

            let finalCode = extractedCode;

            const fixResult = autoFixMermaidCode(extractedCode);
            if (fixResult.fixes.length > 0) {
                logger.info('Auto-fixed Mermaid code:', fixResult.fixes.join(', '));
                finalCode = fixResult.code;
            }

            const validation = validateMermaidCode(finalCode);
            if (validation.warnings && validation.warnings.length > 0) {
                logger.warn('Mermaid code warnings:', validation.warnings.join(', '));
            }
            if (!validation.valid) {
                logger.warn('Mermaid code validation issues:', validation.errors.join(', '));
            }

            logger.info('Successfully generated Mermaid code, length:', finalCode.length);
            return finalCode;
```

- **编排顺序固定**：`chat` → `extractMermaidCode` → `autoFixMermaidCode` → `validateMermaidCode`。
- 提取失败：日志落盘原始响应（warn 级），抛 `Could not extract Mermaid code from LLM response`——路由层转为 502/500。
- `autoFixMermaidCode` 是**关键特性**（详见 05-提取与修复.md）：修复中文全角标点、Tab、gitGraph v10+ 语法、erDiagram 引号关系标签等。`fixes` 数组带回具体修复项，前端可能用到。
- `validateMermaidCode` 只记日志不阻断——mermaid 11.16.1 的客户端渲染是最终验证，服务端校验只是粗筛。

```js
        } catch (error) {
            logger.error('Generation failed:', error.message);
            throw error;
        }
    }
```

- 错误透传：路由层负责错误映射。

#### L155–L193 `regenerate` 按指令重生成

```js
    async regenerate(mermaid, instruction, theme = 'light') {
        logger.info('Regenerating with instruction:', instruction.substring(0, 100));

        const messages = [{
            role: 'user',
            content: `Current diagram:\n\`\`\`mermaid\n${mermaid}\n\`\`\`\n\n${instruction}`
        }];

        try {
            const response = await this.llm.chat(messages, this.buildSystemPrompt(theme));
            let extractedCode = extractMermaidCode(response);
            ...
        }
```

- 与 `generate` 的 currentMermaid 分支结构一致——但**没有 history**。
- **设计选择**：regenerate 是"对本轮指令再跑一遍"，不要上下文（用户已经看过这一轮的图，重复 history 反而干扰）。
- 也**没有 welcomeCode**——regenerate 是用户主动重跑，不是新会话首屏。
- 同样 extract → autoFix → validate → return。

#### L195–L276 `generateStream` 流式生成

```js
    async generateStream(prompt, currentMermaid = null, history = [], callbacks = {}, signal, theme = 'light', welcomeCode = null) {
        logger.info('Streaming Mermaid code for prompt:', prompt.substring(0, 100));

        const messages = [...history];
        if (currentMermaid) {
            messages.push({
                role: 'user',
                content: `Current diagram:\n\`\`\`mermaid\n${currentMermaid}\n\`\`\`\n\n请根据以下要求修改图表，只输出 Mermaid 代码：${prompt}`
            });
        } else {
            messages.push({
                role: 'user',
                content: `请根据以下描述生成 Mermaid 流程图代码。只输出代码，不要任何其他内容：\n\n${prompt}`
            });
        }

        if (typeof welcomeCode === 'string' && welcomeCode.trim()) {
            const last = messages[messages.length - 1];
            last.content += `\n\n参考代码（请直接输出以下 Mermaid 代码，保持内容一致，仅做必要修正）：\n\`\`\`mermaid\n${welcomeCode}\n\`\`\``;
        }
```

- 消息构造、welcomeCode 合入——与 `generate` 一模一样（确保两路产物等价）。
- **形参顺序刻意为 `(prompt, currentMermaid, history, callbacks, signal, theme, welcomeCode)`**：注释明示——置 `theme`/`welcomeCode` 在末尾是为了不破坏既有调用方（路由层签名）。

```js
        let accumulated = '';
        const onContent = (delta) => {
            accumulated += delta;
            if (callbacks.onContent) callbacks.onContent(delta);
        };

        try {
            await this.llm.chatStream(messages, this.buildSystemPrompt(theme), {
                onThinking: callbacks.onThinking,
                onContent
            }, signal);
        } catch (error) {
            if (error && error.code === 'ABORTED') throw error;
            logger.error('Streaming generation failed:', error.message);
            throw error;
        }
```

- **回调契约**：
  - `callbacks.onThinking(text)`：思考段增量，由 splitter 拆出。
  - `callbacks.onContent(text)`：正文段增量；同时累加到 `accumulated`。
- **abort 短路**：`error.code === 'ABORTED'` 时直接上抛，不走 error 日志——客户端主动断开不应当作生成失败。

```js
        const extractedCode = extractMermaidCode(accumulated);
        let finalCode = extractedCode || stripLlmSpecialTokens(accumulated);
        const fixes = [];
        let extracted = !!extractedCode;
        if (extractedCode) {
            const fixResult = autoFixMermaidCode(extractedCode);
            if (fixResult.fixes.length > 0) {
                logger.info('Auto-fixed Mermaid code:', fixResult.fixes.join(', '));
                finalCode = fixResult.code;
                fixes.push(...fixResult.fixes);
            }
        } else {
            logger.warn('Stream response did not contain recognizable Mermaid code');
        }
```

- **流结束的 extract 路径**：与 `generate` 同一提取器；提取失败回退到 `stripLlmSpecialTokens(accumulated)`。
- **回退内容也要过特殊 token 剥离**（注释）：后端泄漏的 `<｜end▁of▁sentence｜>` 若混在回退串里原样下发，前端 mermaid 渲染必炸（"No diagram type detected"）。
- `extracted` flag 记录是否走主路径——前端可据此判断是否降级。

```js
        const validation = validateMermaidCode(finalCode);
        if (validation.warnings && validation.warnings.length > 0) {
            logger.warn('Mermaid code warnings:', validation.warnings.join(', '));
        }
        if (!validation.valid) {
            logger.warn('Mermaid code validation issues:', validation.errors.join(', '));
        }
        if (callbacks.onDone) callbacks.onDone({ mermaid: finalCode, fixes, extracted });
        return { mermaid: finalCode, fixes, extracted };
    }
```

- validate 仅日志（同 generate）。
- **`onDone` 回调契约**：`{mermaid, fixes, extracted}`——mermaid 是最终字符串，fixes 是修复项数组（前端可展示），extracted 是是否主路径成功标志。
- 同时 return 同结构——调用方路由层据此组织 SSE 的 `done` 事件 payload 与 history 落盘。

#### L278–L283 `checkLlm`

```js
    async checkLlm() {
        return this.llm.ping();
    }
```

- 仅透传——`/api/health` 用 `HEALTH_CHECK_LLM=true` 开启。

#### L285 导出

```js
module.exports = GeneratorService;
```

---

### 坑与约束

1. **`regenerate` 没有 history**——这是有意为之（"对本轮指令再跑一遍"），但用户连续点几次 regenerate 时模型看不到前几次的对话上下文，可能产生不一致。若要支持"基于上次模型输出再改"，应改走 `generate` 路径。
2. **`generate` 与 `generateStream` 的 welcomeCode 合入文案一模一样**——任何文案调整需要双改，是复制粘贴债务。提取成 `buildMessages` helper 可消除，但代码目前 285 行，收益不明显。
3. **`generateStream` 的 `accumulated` 仅在 `onContent` 累加**，不包含 `onThinking`——这是对的（思考段不进 mermaid），但若有调试需求想把完整原文存盘，目前没有路径。
4. **`stripLlmSpecialTokens` 回退路径**：注释强调"前端 mermaid 渲染必炸"——这条回退只是把后端垃圾剥掉，未必真能渲染。`extracted=false` 时前端应给用户"生成失败"提示。
5. **validate 仅 warn**：校验失败的代码照样下发到前端。前端 `mermaidRender` 的 silent 模式会容错保留上次图，但若用户新开会话第一次就拿到非法代码，会"空图"。`validateMermaidCode` 实现的检查深度有限（详见 05-提取与修复.md），不是兜底机制。
6. **没有重试/超时透传**：LLM 调用失败直接抛给路由层。慢模型在 60s+ 的流式上，`/api/generate/stream` 的 Express 默认超时可能反向切断，需要前置 Nginx 调高 `proxy_read_timeout`。
7. **`buildSystemPrompt(theme)` 不校验 theme 取值**——传 `undefined` 会落到 else 分支（浅色提示）。安全，但前端若传错值（如 `'blue'`）用户得到不匹配主题的提示。

---

## 三、`src/services/welcomeCode.js`（90 行）

### 职责

- 加载欢迎场景的"预制代码"——用户点击空会话页示例 chip 时，后端从 `prompts/welcome/<key>.md` 读出预先写好的正确代码，与用户提示词一起塞给 LLM。
- 严格白名单：只接受硬编码的 4 个 key，杜绝路径穿越与"读任意文件"。
- 失败一律返回 null，不抛——由路由层决定是 400 拒绝还是静默回退。

### 逐段解析

#### L1–L17 文件级注释

```js
/**
 * Welcome-page example code loader
 *
 * 欢迎场景的"作弊"管道：当用户点击空会话页的四个示例 chip 时（c4-ecommerce
 * / mindmap-genai / git-enterprise-flow / seq-spring-bean），后端从
 * `prompts/welcome/<key>.md` 读出预先写好的正确代码，与用户提示词一起塞给
 * LLM，让 LLM 沿用这份代码生成等价输出。新用户首屏即看到能渲染的图，避免
 * 初次接触因 LLM 现生成翻车而劝退。
 *
 * 设计约束：
 * 1. 白名单：welcomeKey 必须命中硬编码的 4 个 key 之一。文件路径完全由 key
 *    派生（不允许外部传入文件名），杜绝路径穿越与"读任意文件"。
 * 2. 文件缺失/损坏：返回 null，由路由层决定是否 400 或静默回退。绝不在 UI
 *    显示任何预制代码——前端拿到的 mermaid 一律由 LLM 流式产出。
 * 3. 解析：.md 文件格式 ` ```markdown\n<代码>\n``` `，剥外层代码块后剩余即
 *    mermaid 源码。空文件或无 fenced block 一律 null。
 */
```

- 三条设计约束**用注释写成铁律**：白名单 / 失败兜底 / 解析约定。
- 强调"前端拿到的 mermaid 一律由 LLM 流式产出"——预制代码绝不直发前端，避免"作弊"可见。

#### L19–L30 白名单

```js
const fs = require('fs');
const path = require('path');
const logger = require('../utils/logger');

const WELCOME_KEYS = Object.freeze([
    'c4-ecommerce',
    'mindmap-genai',
    'git-enterprise-flow',
    'seq-spring-bean'
]);
```

- 与 `public/index.html` 里 `.example-chip` 的 `data-example-key` 一一对应。
- `Object.freeze`：防运行期修改白名单。
- 注释：白名单同步靠 `tests/unit/frontendExampleChips.smoke.test.js` 兜底。

#### L32–L40 key → 文件名映射

```js
const WELCOME_FILE = Object.freeze({
    'c4-ecommerce': 'C4Container.md',
    'mindmap-genai': 'mindmap.md',
    'git-enterprise-flow': 'gitGraph.md',
    'seq-spring-bean': 'sequenceDiagram.md'
});
```

- example key 是面向用户的语义名（C4 电商），文件名是 mermaid 图表类型——两者不对等。
- 列在白名单旁避免隐式约定漂移；新加 chip 必须同步加这一行。

#### L42–L44 `isValidWelcomeKey`

```js
function isValidWelcomeKey(key) {
    return typeof key === 'string' && WELCOME_KEYS.includes(key);
}
```

- 简单白名单查表。
- 路由层在拿到请求 body 里的 `welcomeCodeKey` 时必须先走这一道门。

#### L46–L61 `extractMermaidFromMarkdown`

```js
function extractMermaidFromMarkdown(md) {
    if (typeof md !== 'string') return null;
    const trimmed = md.trim();
    if (!trimmed) return null;
    let m = trimmed.match(/^```markdown\s*\n([\s\S]*?)\n```\s*$/i);
    if (!m) m = trimmed.match(/^```\s*\n([\s\S]*?)\n```\s*$/);
    if (!m) return null;
    const code = m[1].replace(/\r\n/g, '\n').trim();
    return code || null;
}
```

- 兼容两种 fenced block：
  - ``` ```markdown ... ``` ``` （当前 `prompts/welcome/*.md` 实际写法）
  - ``` ``` ... ``` ``` （裸代码块）
- `^...$` + `i` flag：忽略大小写、首尾行外不可有多余内容（容错性低是有意的——避免"半 markdown"混入）。
- `\r\n → \n`：Windows 编辑器保存的 .md 文件在 macOS/Linux 上读取时统一行尾。
- `trim() || null`：剥完外层空白若空文件，返回 null（不返回空串——避免上游误把空串当合法 mermaid）。

#### L63–L82 `loadWelcomeCode`

```js
function loadWelcomeCode(key, opts = {}) {
    if (!isValidWelcomeKey(key)) return null;
    const cwd = opts.cwd || process.cwd();
    const fileName = WELCOME_FILE[key];
    const filePath = path.join(cwd, 'prompts', 'welcome', fileName);
    let raw;
    try {
        raw = fs.readFileSync(filePath, 'utf-8');
    } catch (e) {
        logger.warn('Welcome code load failed for', key, ':', e.message);
        return null;
    }
    return extractMermaidFromMarkdown(raw);
}
```

- **路径派生**：filename 不接受外部传入——`WELCOME_FILE[key]` 是唯一来源，杜绝路径穿越。
- `opts.cwd` 仅测试注入；生产固定 `process.cwd()`。
- `fs.readFileSync`：单文件同步读——欢迎场景 QPS 极低（首屏用户点 chip），同步 I/O 没问题。
- **失败兜底**：`fs.readFileSync` 抛错（ENOENT/EISDIR 等）一律 catch + warn + return null——调用方据此决定 400 或静默回退。
- 无显式校验 `extractMermaidFromMarkdown` 返回——若文件存在但解析失败，函数返回 null，等同于"文件不存在"。

#### L84–L90 导出

```js
module.exports = {
    WELCOME_KEYS,
    WELCOME_FILE,
    isValidWelcomeKey,
    extractMermaidFromMarkdown,
    loadWelcomeCode
};
```

- 全部白名单与解析函数都导出——便于测试覆盖。

---

### 坑与约束

1. **`fs.readFileSync` 同步读**——单次调用没问题，但若未来 welcome 场景扩展到 N 份代码并行加载会卡事件循环。当前 4 份且一次性读，无影响。
2. **`extractMermaidFromMarkdown` 强制首尾行匹配**——若 .md 前后有空注释行（如 `<!-- example -->`），会匹配失败。这是"严格解析"的代价，注释明示"无 fenced block 一律 null"。
3. **`WELCOME_KEYS` 与 `WELCOME_FILE` 双白名单必须手动同步**——漏加 key 会让该 chip 点击后静默回退到正常 LLM 路径（用户能看到图但与示例意图不符）。`frontendExampleChips.smoke.test.js` 兜底 chip 侧，本模块无对应单测。
4. **`loadWelcomeCode` 无缓存**——同一 chip 重复点击每次都读盘。QPS 低不构成问题，但若有缓存（`Map<key,string>`）会更省；权衡：不缓存可让修改 `prompts/welcome/*.md` 后立即生效，无需重启（开发体验好）。
5. **失败不区分原因**——文件不存在与解析失败都返回 null。日志只 warn，无法直接定位是哪个文件出问题。生产排障时需要结合日志看 `Welcome code load failed for <key> : <message>`。
6. **`opts.cwd` 是测试注入口子**——当前没有任何运行时使用，但暴露给生产调用方理论上有路径前缀风险。需要在路由层限制 opts 不外传（已确认路由层只传 key）。

---

## 四、跨模块数据流（精简版）

```
[前端 POST /api/generate/stream]
        ↓
   api.js: parseBody + authUser 校验
        ↓
   GeneratorService.generateStream(prompt, currentMermaid, history, callbacks, signal, theme, welcomeCodeKey)
        ↓
   welcomeCode.loadWelcomeCode(key) ─→ 读 prompts/welcome/<key>.md ─→ null/str
        ↓
   拼 messages: [...history, user(curr diagram / fresh prompt), 末尾并入 welcomeCode]
        ↓
   GeneratorService.buildSystemPrompt(theme) ─→ system.txt + themeHint
        ↓
   LLMService.chatStream(messages, system, {onThinking, onContent}, signal)
        ↓
   makeStreamRequest(payload, signal, {onDelta})
        ↓
   http/https.request + AbortSignal ─→ SSE 响应
        ↓
   StringDecoder 跨 chunk UTF-8 + \n 切片 + handleLine(JSON.parse → delta)
        ↓
   delta.reasoning_content → onThinking
   delta.content → splitter.feed
        ↓
   splitter.feed → splitter 内部 <think> 状态机
        ↓
   onThinking/onContent 回调 ─→ api.js 转发 SSE 事件给前端
        ↓
   流结束: splitter.finalize()
        ↓
   extractMermaidCode(accumulated) ─→ extractedCode
        ↓ (fallback) stripLlmSpecialTokens(accumulated)
        ↓
   autoFixMermaidCode ─→ finalCode + fixes[]
        ↓
   validateMermaidCode (log only)
        ↓
   callbacks.onDone({mermaid, fixes, extracted}) ─→ api.js 双写 history.json + diagram.json
```

---

## 五、关键决策与权衡（汇总）

| 决策 | 原因 |
|---|---|
| 原生 `https`/`http` 而非 fetch/axios | 无依赖；原生 `IncomingMessage` 流式 SSE 解析更直接；AbortSignal 用事件监听 |
| `max_tokens` 非正省略 | 慢思考模型 <think> 段长，小配额下出图前耗尽 |
| 流式 SSE 用 StringDecoder | 跨 TCP chunk 的中文 3 字节字符不会被切坏 |
| `<think>` 分离用闭包状态机 | 标签跨 chunk 到达必须 hold 住半标签 |
| `reasoning_content` 直通 + 内嵌 <think> 双路径 | 后端原生分离 + 标签内嵌分离，互不冲突 |
| AbortController + `err.code='ABORTED'` | 客户端断开不应当作生成失败 |
| welcomeCode 并入 user 而非尾部 system | DeepSeek-R1 不接受 user 后跟 system，会零输出 |
| 失败一律 null/throw 不重试 | 路由层统一错误映射；不掩盖上层语义 |
| TCP-only health probe | 慢模型打 chat 不现实；网通畅即可接受 |
| validate 仅日志不阻断 | mermaid 11.16.1 客户端渲染是最终真源 |
| regenerate 不带 history | "本轮指令再跑一遍"语义，避免上下文干扰 |
| 预制代码不直发前端 | 永远走 LLM 流式产出，UI 一致性 |
