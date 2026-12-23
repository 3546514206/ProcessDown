# 07 PNG 导出与 SVG 文本化

> 覆盖文件：
> - `src/services/export.js`（137 行）
> - `src/utils/svgForeignObjectToText.js`（219 行）
> - `public/js/svg-foreignobject-to-text.js`（224 行，前端孪生副本）
>
> 链路：前端 `export.js` POST `/api/export/png` → `src/services/export.js` → resvg-wasm → PNG buffer

## 一、`src/services/export.js`（137 行）

### 职责

服务端 SVG→PNG 渲染器。输入是 mermaid 在浏览器端生成的 SVG 字符串，输出是 PNG 的 `Buffer`（前端 `Blob` 下载）。选型 `@resvg/resvg-wasm` 是因为它是**纯 WASM 实现**：没有 C++ 原生依赖，`node_modules` 在 macOS / Windows / Linux 之间可以直接拷贝，省掉 `node-gyp` 编译链和分发镜像的运行时差异。

### 逐段解析

```js
/**
 * Export Service
 * Converts SVG to PNG using @resvg/resvg-wasm (pure WASM, cross-platform).
 * Loads Source Han Sans SC as the default font so Chinese text renders
 * consistently across macOS / Windows / Linux.
 */
```

文件头注释：把"为什么用 resvg-wasm"和"为什么挂思源黑体"两个非显然决定写在头部，是项目注释风格（讲**为什么**而非是什么）。

```js
const fs = require('fs');
const path = require('path');
const { Resvg, initWasm } = require('@resvg/resvg-wasm');
const logger = require('../utils/logger');
// foreignObject → text：mermaid 11.x 把 flowchart / stateDiagram-v2 等图表的节点
// 文字塞进 <foreignObject><div xmlns=...xhtml>，但 resvg-wasm（SVG 1.1 子集实现）
// 直接跳过 foreignObject 子树 → PNG 导出空白。归一化为原生 <text>/<tspan> 后 resvg
// 能正确栅化中文。详见 svgForeignObjectToText.js 顶部注释。
const { convertForeignObjectToText } = require('../utils/svgForeignObjectToText');
```

- `L8-9`：标准 `fs` / `path`，无任何 helper 抽象。
- `L10`：只引入 `Resvg`（渲染器）和 `initWasm`（WASM 字节初始化），没引入 `RenderingOptions` 之类的常量——resvg 的配置走普通对象字面量。
- `L11`：项目自研 logger（`src/utils/logger.js`，落 `run/processdown.log`，TTY 才镜像到 stdout）。
- `L12-15`：详细注释解释为什么需要 `convertForeignObjectToText`——把"为什么"贴在调用点而非工具文件里，因为这是**消费方驱动的解释**。
- `L16`：纯函数导入，无副作用，调用安全。

```js
const FONT_PATH = path.join(__dirname, '../../assets/fonts/SourceHanSansSC-Regular.otf');
const WASM_PATH = require.resolve('@resvg/resvg-wasm/index_bg.wasm');
const FONT_FAMILY = 'Source Han Sans SC';
```

- `L18`：思源黑体（Source Han Sans SC，Adobe 与 Google 联合发布的开源中文字体）作为嵌入字体。**关键动机**：mermaid 节点文字大量含中文，而服务端容器（特别是 Linux Docker）几乎肯定没装 CJK 字体——不内置就会缺字（□ tofu）或回退到不支持中文的默认字体。
- `L19`：`require.resolve` 走 Node 解析器锁定 WASM 绝对路径，比 `path.dirname(require.resolve('...')) + '/index_bg.wasm'` 更稳。
- `L20`：字体名常量。所有归一化都指向这一个名字——`@resvg/resvg-wasm` 用 `defaultFontFamily` 兜底匹配 SVG 里没指定字体的 `<text>`。

```js
let wasmReady = null;
let fontBuffer = null;
```

- `L22-23`：**模块级单例缓存**。`wasmReady` 是 `Promise<undefined>`（懒初始化用 null 哨兵 + cached promise 模式），`fontBuffer` 是 `Uint8Array`。两个值在进程生命周期内**只读一次**。

为什么是单例：
1. `initWasm` 内部会把 WASM 字节喂给 WebAssembly.Module，是相对重的操作（几十 KB 的字节 → 实例化）。每张图都重 init 一次会浪费 CPU 和内存。
2. `fontBuffer` 是 `Uint8Array`（约 10MB 量级的 OTF 字节）。读一次磁盘 + 持有引用，进程复用即可。
3. Node 单进程多请求并发：第一个请求触发初始化，后续所有请求共享。

```js
function ensureWasm() {
    if (!wasmReady) {
        wasmReady = (async () => {
            const wasmBuffer = await fs.promises.readFile(WASM_PATH);
            await initWasm(wasmBuffer);
            logger.debug('resvg-wasm initialized');
        })();
        wasmReady.catch(() => {
            wasmReady = null;
        });
    }
    return wasmReady;
}
```

- `L25-37`：懒初始化 + 失败可重试的经典写法。
  - 关键点：IIFE 立刻把 promise 赋值给 `wasmReady`，让并发请求都 `await` 到同一个 promise，避免 race condition（"两个请求同时触发 init，WASM 被初始化两次"——虽然技术上 `initWasm` 可能幂等，但不依赖这一点）。
  - `.catch(() => { wasmReady = null; })`：**失败后清缓存**。如果首次 init 失败（磁盘读错误、字节损坏），第二次调用能再试，而不是被永久坏 promise 卡死。
  - 注释说"懒加载，失败可重试"——就是这个 `.catch` 兜底。

```js
async function ensureFont() {
    if (!fontBuffer) {
        const raw = await fs.promises.readFile(FONT_PATH);
        fontBuffer = new Uint8Array(raw);
        logger.debug(`Font loaded: ${FONT_PATH}, ${fontBuffer.length} bytes`);
    }
    return fontBuffer;
}
```

- `L39-46`：与 `ensureWasm` 同样的模式，但**没有失败重试**。理由：字体读失败和 WASM 失败性质不同——前者是磁盘问题（极少见且持续），后者更可能是初始化边界问题。
- `L42`：`new Uint8Array(raw)` 把 Node 的 `Buffer` 包成 `Uint8Array`，resvg-wasm 的 WASM 接口要的是 `Uint8Array` 而非 Node `Buffer`——ABI 差异。
- `L43`：`logger.debug` 而非 `info`：font 加载是预期内的常规动作，不该污染 info 级别。

```js
function normalizeFontFamily(svgString) {
    return svgString
        .replace(/font-family\s*=\s*"[^"]*"/gi, `font-family="${FONT_FAMILY}"`)
        .replace(/font-family\s*:\s*[^;"'}]+/gi, `font-family: ${FONT_FAMILY}`);
}
```

- `L48-52`：**全局字体归一化**。两条正则：
  1. 匹配属性形式 `font-family="..."`（SVG attribute）；
  2. 匹配 CSS 形式 `font-family: ...;`（内联 style）。
- 为什么是归一化而非注入：mermaid 输出的 SVG 里已经到处散布了 `font-family: "???"`——可能是 `"Helvetica"`、`"trebuchet ms"`、`"Verdana"` 等。服务端没这些字体（Linux 容器默认没装），会回退到默认 sans-serif，但**默认 sans-serif 也不一定含中文**。直接全部替换成 `Source Han Sans SC` 一次解决两个问题。
- 注释里的动机在 `export.js` 头部已经写了"Chinese text renders consistently"——本函数是**实施点**。
- `gi` / `i` flag：忽略大小写（SVG 属性大小写不敏感）。
- ⚠️ 边界：第二条正则 `[^;"'}]+` 会贪婪吃掉分号前的所有空白，但不会跨界到下一个属性——靠 `;` 终止即可。

```js
class ExportService {
    async svgToPng(svgString, scale = 1, bgColor = '#ffffff') {
```

- `L54-55`：单一公共方法 `svgToPng`，参数是 SVG 字符串、缩放倍数（1/2/3）、背景色。导出路由 `/api/export/png` 直接转发这三个参数。

```js
        if (!svgString || typeof svgString !== 'string') {
            throw new Error('Invalid SVG string');
        }
```

- `L56-58`：类型守卫。`!svgString` 同时覆盖 `''` / `null` / `undefined`。

```js
        await ensureWasm();
        const font = await ensureFont();
```

- `L60-61`：先把 WASM 和字体准备好。两个 `await` 是顺序的——`ensureWasm` 失败直接抛错，不会进入后续渲染。

```js
        const dims = this.extractSvgDimensions(svgString);
        const targetWidth = Math.round(dims.width * scale);
        const targetHeight = Math.round(dims.height * scale);

        if (targetWidth > 8192 || targetHeight > 8192) {
            throw new Error(
                `Output dimensions ${targetWidth}x${targetHeight} exceed 8192px limit ` +
                `(original: ${dims.width}x${dims.height}, scale: ${scale}x). Try a lower scale.`
            );
        }
```

- `L63-65`：从 SVG 提取 viewBox 或 width/height，乘以 scale 得到目标像素。
- `L67-72`：**8192 像素上限**。resvg-wasm 在单边超过 8192 时会分配巨大纹理（线性正比于 width×height×4 字节），会触发 OOM 或 WASM OOM。8192 是经验上限（也是很多位图软件的安全边界）。
- 错误信息给出**建议操作**（"Try a lower scale"）而非纯报错，路由层会原样回给前端。

```js
        const normalizedSvg = convertForeignObjectToText(normalizeFontFamily(svgString));
```

- `L74`：核心归一化流水线：`fontFamily 归一化 → foreignObject 转 text`。两个转换都在 SVG 字符串层做，无 DOM 依赖。

```js
        const options = {
            fitTo: { mode: 'zoom', value: scale },
            font: {
                fontBuffers: [font],
                defaultFontFamily: FONT_FAMILY,
                loadSystemFonts: false,
            },
            dpi: Math.min(300, Math.round(150 * scale)),
        };
```

- `L76-84`：resvg 的渲染配置。
  - `fitTo: { mode: 'zoom', value: scale }`：**`zoom` 模式**直接把渲染目标按 scale 缩放。比 `'width'/'height'` 更直接。
  - `fontBuffers`：把内嵌字体喂给 resvg 字体解析器。resvg 不会从容器系统读字体——必须显式 `fontBuffers` 数组。
  - `loadSystemFonts: false`：**显式关闭**系统字体加载。这是性能优化——跳过 `fontconfig`（Linux）/ `CoreText`（macOS）的扫描，避免冷启动延迟。代价是：SVG 里出现 `Source Han Sans SC` 之外的字体名时，resvg 找不到就**会回退到默认字体**（即 `defaultFontFamily`）。这里兜底成 `Source Han Sans SC`，闭环。
  - `dpi: Math.min(300, Math.round(150 * scale))`：DPI 随 scale 增长，1x→150、2x→300、3x→300（封顶）。`Math.min(300, ...)` 防止 3x 时变成 450（4K 屏友好但 PNG 文件爆涨）。

```js
        if (bgColor !== 'transparent') {
            options.background = bgColor;
        }
```

- `L86-88`：背景色处理。`transparent` 是 resvg 的关键字，**不要**作为 CSS 颜色值设进去——`resvg` 会把它当字符串塞进 SVG 背景处理，行为是直接画透明而非报错。**显式分支**避免这个 footgun。
- 路由层已经把 `'dark' | 'light' | 'transparent'` 三种值映射成具体颜色（`#1e1e36` / `#ffffff` / `'transparent'`，见 `parseBackgroundColor`）。

```js
        logger.debug(`Exporting PNG: ${targetWidth}x${targetHeight}, dpi: ${options.dpi}`);

        try {
            const resvg = new Resvg(normalizedSvg, options);
            const rendered = resvg.render();
            const pngBytes = rendered.asPng();
            rendered.free();
            const pngBuffer = Buffer.from(pngBytes);
            logger.debug('PNG generated successfully, size:', pngBuffer.length, 'bytes');
            return pngBuffer;
        } catch (err) {
            logger.error('Resvg processing error:', err.message, err.stack);
            const wrapped = new Error(`Failed to process SVG: ${err.message}`);
            wrapped.cause = err;
            throw wrapped;
        }
    }
```

- `L90-105`：渲染主循环。
  - `L93`：`new Resvg(svg, options)`——构造时 resvg 会立刻解析 SVG（在 WASM 里）。失败抛错。
  - `L94-96`：`render()` 返回的 `Rendered` 对象持有 WASM 侧分配的像素 buffer。`asPng()` 编码成 PNG 字节数组。**`free()` 必须显式调用**——resvg-wasm 的 WASM 内存是手动的，不调 free 不会立刻 OOM，但每张图残留几 MB 像素，进程跑久了会爆。**`try` 块尾部调 `free()` 是因为只有 `render()` 成功了才能 free，失败时 resvg 内部已自行清理**——`free()` 在异常路径上不存在。
  - `L97`：`Buffer.from(pngBytes)`：resvg 给的是 `Uint8Array`，Node `http` 响应体要 `Buffer`。
  - `L98`：`logger.debug` 输出 PNG 字节数。生产环境调高日志级别后这些调试信息自动消失。
  - `L100-104`：**错误包装**。resvg 抛的错带的是 WASM 层的 stack（不可读），包一层 `Failed to process SVG: <原始消息>` 提升可读性，`.cause = err` 保留原 stack 供排查。
  - 路由层会捕获并返回 500 JSON（`{error: ...}`）。

```js
    extractSvgDimensions(svgString) {
        const vbMatch = svgString.match(/viewBox\s*=\s*"([\d.\-eE]+)\s+([\d.\-eE]+)\s+([\d.]+)\s+([\d.]+)"/);
        if (vbMatch) {
            return { width: parseFloat(vbMatch[3]), height: parseFloat(vbMatch[4]) };
        }

        const svgTagMatch = svgString.match(/<svg[^>]*>/i);
        if (svgTagMatch) {
            const tag = svgTagMatch[0];
            const w = tag.match(/width\s*=\s*"([\d.]+)/);
            const h = tag.match(/height\s*=\s*"([\d.]+)/);
            if (w && h) {
                return { width: parseFloat(w[1]), height: parseFloat(h[1]) };
            }
        }

        return { width: 800, height: 600 };
    }
```

- `L108-125`：尺寸提取。
  - **第一优先**：`viewBox`（SVG 规范里是设计坐标系）。`viewBox="minX minY width height"`，取后两个数字。
  - **第二优先**：`<svg width="..." height="...">` 属性。
  - **兜底**：800×600。
- mermaid 11.x 的输出**总带 viewBox**（`getBoundingClientRect` 也用它），所以第一分支基本总是命中。
- 兜底 800×600 是 SVG 默认画布尺寸——选这个值是"如果 SVG 完全没法分析，至少给个合理大小让 resvg 跑得起来"。

```js
    parseBackgroundColor(bgType) {
        switch (bgType) {
            case 'dark': return '#1e1e36';
            case 'light': return '#ffffff';
            case 'transparent': return 'transparent';
            default: return '#1e1e36';
        }
    }
}
```

- `L127-134`：背景色三态映射。`#1e1e36` 是项目深色主题色（与前端 CSS 变量一致）。
- `default` 也走 `'dark'`——历史兼容（早期只有 dark/light 两态）。**注意**：非法值不会报错，会静默走 dark——路由层校验是责任边界。

```js
module.exports = ExportService;
```

- `L137`：单例类导出，但服务实例化在路由 handler 里——`new ExportService()` 是无状态对象，可以反复构造。

### 坑与约束

1. **字体大小与浏览器/容器差异**：`SourceHanSansSC-Regular.otf` 是 204217 行（≈ 10MB）。**嵌入进进程驻留内存**——`fontBuffer` 单例不释放。对于 256MB 内存的容器是显著开销。如果以后想要更省内存，可以改成 mmap 或按需卸载，但当前单进程低并发场景下不必要。
2. **`fitTo: zoom` 与 `dpi` 双缩放**：`fitTo` 控制目标像素数，`dpi` 控制每英寸点数。`scale=3x` 时 `fitTo=3` + `dpi=300` 同时拉到 3 倍，PNG 文件大小是 1x 的 ~9 倍（约几 MB）——前端下载会显著变慢。3x 主要用于打印。
3. **8192 像素硬限制**：`/api/export/png` 在超过时直接 500。前端 `export.js` 没做尺寸预估——用户点 3x 在超大图上会失败。建议前端按 `viewBox` 算出预期尺寸，超过 8000 就禁用 3x 选项。
4. **`loadSystemFonts: false` 副作用**：SVG 里的 `font-family` 名称如果不是 `Source Han Sans SC`，resvg 会回退到 `defaultFontFamily`——而本服务把 `defaultFontFamily` 也设成 `Source Han Sans SC`，所以**事实上只能渲染思源黑体**。如果未来要支持多字体切换，需要把 `fontBuffers` 数组扩成多种字体并移除 `defaultFontFamily`。
5. **`rendered.free()` 在 catch 外**：resvg 抛错时 `rendered` 变量未定义，WASM 侧的内存由 resvg 自身在 `destroy` 时清理——`free()` 必须在 try 内部、`render()` 成功之后才能调。这个微妙的顺序是 resvg-wasm API 的硬约束。
6. **错误消息含用户内容**：resvg 抛错时会把 SVG 解析失败的位置带进 message，可能含 mermaid 节点文本。`logger.error` 落盘前**不过滤**——日志侧要意识到这点。
7. **`viewBox` 正则不接受单位后缀**：`[\d.\-eE]+` 匹配 `123`、`1.5`、`1e3`，但不匹配 `123px`、`50%`。mermaid 不输出带单位的 viewBox，但**第三方 SVG 可能**——会回退到 width/height 解析，行为可预测但不一致。
8. **多进程场景下 WASM 单例失效**：当前是单 Node 进程，`module-level` 单例 OK。如果未来加 PM2 cluster 或多 worker，每个 worker 都会重新 init——这是合理的（每个 worker 独立地址空间），但要意识到不是全局单例。

---

## 二、`src/utils/svgForeignObjectToText.js`（219 行）

### 职责

**纯函数** SVG 字符串转换器：把 mermaid 11.x 输出的 `<foreignObject><div xmlns=...xhtml>...</div></foreignObject>` 子树扁平化成原生 `<text>/<tspan>`。零依赖（只用 `String.prototype.replace` / `RegExp`），可在 Node 与浏览器两端运行。

### 逐段解析

文件头注释（`L1-27`）已经把设计要点写得很完整：为什么需要（两条导出链路的消费方都不解析 XHTML）、设计要点（纯 regex、解析失败回原串、几何复刻方式、多行处理、字体属性优先级）。下面不再重复注释内容。

```js
// 匹配一个完整 <foreignObject ...>...</foreignObject> 块（非贪婪、跨行）
const FO_BLOCK_RE = /<foreignObject\b([^>]*)>([\s\S]*?)<\/foreignObject>/gi;
```

- `L30`：核心正则。
  - `\b`：词边界，避免匹配 `<foreignObjectXxx>`。
  - `([^>]*)`：属性块。**不跨 `>`**，所以不会把内嵌的 `>` 字符误吞。
  - `([\s\S]*?)`：inner HTML，**非贪婪** + 跨行（`[\s\S]` 而非 `.`，后者默认不匹配换行）。
  - `<\/foreignObject>`：闭合标签。
  - `g` flag：全局替换。
  - `i` flag：大小写不敏感（SVG 规范层面属性大小写不敏感）。
- ⚠️ **已知限制**：如果 mermaid 输出的 SVG 里 `<foreignObject>` 嵌套（理论上不会），非贪婪会从最内层闭合开始配对，把内层 `</foreignObject>` 错认为外层的闭。当前 mermaid 11.16.1 不会嵌套，是安全的。

```js
function attrOf(tag, name) {
    const re = new RegExp('\\b' + name + '\\s*=\\s*"([^"]*)"', 'i');
    const m = tag.match(re);
    return m ? m[1] : null;
}
```

- `L32-36`：从属性块字符串里取某个属性值。
  - 不走 `new DOMParser()` 是因为**纯字符串处理避免依赖**（AGENTS.md 强调简单至上）——Node 标准库没 DOMParser。
  - **只匹配双引号** `="..."`。SVG 属性标准是双引号，mermaid 不会用单引号。
  - 找不到返回 `null`，调用方自行处理（`|| '0'` / `|| 'Arial'` 等兜底）。

```js
function decodeEntities(s) {
    return s
        .replace(/&amp;/g, '&')
        .replace(/&lt;/g, '<')
        .replace(/&gt;/g, '>')
        .replace(/&quot;/g, '"')
        .replace(/&apos;/g, "'")
        .replace(/&#(\d+);/g, (_, d) => String.fromCharCode(parseInt(d, 10)))
        .replace(/&#x([0-9a-fA-F]+);/g, (_, h) => String.fromCharCode(parseInt(h, 16)));
}
```

- `L38-47`：5 个命名实体 + 数字字符引用 + hex 字符引用。
- **为什么需要**：mermaid 把节点文字放 XHTML 时会把 `&` 转成 `&amp;`、`<` 转成 `&lt;`，避免破坏 SVG XML 语法。我们还原后才能拿到原文。
- **顺序很重要**：`&amp;` 必须第一个——否则会先把 `&` 还原，下面的 `&lt;` 被错读为开头的 `&` + `lt;` 字符串。注释里没写顺序，**靠常量替换实现**（`/&amp;/g` 先于 `/&lt;/g`），易踩坑。
- **不支持**：不带分号的 `&amp`（XHTML strict 不允许，mermaid 不会生成）。

```js
function cssGet(styleStr, prop) {
    if (!styleStr) return null;
    const re = new RegExp('(^|[\\s;])' + prop + '\\s*:\\s*([^;]+)', 'i');
    const m = styleStr.match(re);
    return m ? m[2].trim() : null;
}
```

- `L49-54`：从 inline style 字符串取属性值。
  - `(^|[\s;])`：属性名前必须是行首或分号后——避免 `font-family` 误匹配 `my-font-family`。
  - `[^;]+`：值吃到下一个分号。
  - `i` flag：CSS 属性名大小写不敏感。
- **简化假设**：属性值里不含 `;` 字符的 escape。CSS 规范允许但 mermaid 不会用。

```js
function pickTextStyle(styles) {
    // styles: [{styleStr, classNames}]，越靠前越优先
    for (const s of styles) {
        if (!s.styleStr) continue;
        const ff = cssGet(s.styleStr, 'font-family');
        const fs = cssGet(s.styleStr, 'font-size');
        const fw = cssGet(s.styleStr, 'font-weight');
        const c = cssGet(s.styleStr, 'color');
        if (ff || fs || fw || c) {
            return { fontFamily: ff, fontSize: fs, fontWeight: fw, color: c };
        }
    }
    return { fontFamily: null, fontSize: null, fontWeight: null, color: null };
}
```

- `L56-69`：从多个 style 来源里挑第一个有任意字体相关属性的。
  - 注释说"越靠前越优先"——是 CSS 风格的级联：内层 `style` 优先于外层。
  - **但**：返回的四个属性是**非齐整**的——`ff || fs || fw || c` 任一为真就整体返回，里面其他三个还是 `null`（不是上一个的继承值）。这意味着 `pickTextStyle` 的"优先"是"先找到一个有定义的就锁定这个源"——锁定后，**没定义的属性就**保持 `null` **交给后续兜底**，不再查上一个源。
  - 行为上：若 inner div 有 `font-size: 16px` 但没 `color`，返回 `{fontFamily:null, fontSize:'16px', fontWeight:null, color:null}`——然后 `color` 走外层兜底。
  - 这是**有意的**：CSS 里同一个 div 的所有字体属性应该一致；内 div 给了部分说明它有自己的样式意图，没给的应该继承到 SVG 根 / 默认。
  - ⚠️ 一个反直觉：若 inner div 的 style 是 `color: red;`（没字体），会触发 `c` 真，整体返回 `{fontFamily:null, fontSize:null, fontWeight:null, color:'red'}`，然后**字体都回退到默认**——这在 mermaid 的输出里不会发生（mermaid 在同一元素上同时设所有字体属性），但理论上是个边界。

```js
function escapeAttr(s) {
    return String(s).replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;');
}
```

- `L71-73`：属性值转义——只对**属性值**内的特殊字符转义。`>` 不需要转义（属性内 `>` 是合法字符），但 `<` 要（避免被解析成开标签）。

```js
function escapeText(s) {
    return String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}
```

- `L75-77`：文本内容转义。`<` 和 `>` 都要转。

```js
function round(n) {
    return Math.round(n * 100) / 100;
}
```

- `L79-81`：两位小数。避免输出 `12.345678901234` 这种长浮点，让 SVG 字符串长度可控。**精度足够**——人眼分辨不了 0.01 像素差异。

```js
function stripInlineTags(line) {
    // 把 <br> / <br/> 转成 \n 占位；其他内联标签（span/b/i 等）剥掉只留文本
    let s = line.replace(/<br\s*\/?>/gi, '\n');
    s = s.replace(/<\/?[a-zA-Z][^>]*>/g, '');
    return s;
}
```

- `L83-88`：剥内联标签。
  - `<br>` 优先转成换行符（占位，因为后面要按 `\n` 切行）。
  - 其他 `<span>` `<b>` `<i>` `<strong>` 等：简单正则剥除。**注意**：正则 `<[a-zA-Z][^>]*>` 不处理属性值里嵌套的 `>`——但 mermaid 不会在 `<span>` 属性里放含 `>` 的值。
  - **不递归**：如果 `<span><b>x</b></span>` 嵌套，外层被剥掉后内层会保留成 `<b>x</b>`——下一轮调用再剥。**实际是只调用一次**（`extractLines` 里），所以**嵌套标签会残留**。
  - 这是已知简化：mermaid 11.16.1 的实际输出不会嵌套复杂标签（最常见是 `<p><br></p>` 之类），**对 vendored mermaid 的固定输出可靠**。

```js
function extractLines(innerHtml) {
    // 1) 剥外层 <div ...>...</div> 包裹（可能带 xmlns / style / class）
    let body = innerHtml;
    const divMatch = body.match(/^\s*<div\b[^>]*>([\s\S]*)<\/div>\s*$/i);
    if (divMatch) body = divMatch[1];

    // 2) 优先按 <p> 切（每段 = 一行）
    const pMatches = [];
    const pRe = /<p\b[^>]*>([\s\S]*?)<\/p>/gi;
    let m;
    while ((m = pRe.exec(body)) !== null) pMatches.push(m[1]);
    if (pMatches.length > 0) {
        return pMatches
            .map(stripInlineTags)
            .flatMap((s) => s.split('\n'))
            .map((s) => decodeEntities(s).trim())
            .filter(Boolean);
    }

    // 3) 否则按 <br> 切
    const brSplit = decodeEntities(stripInlineTags(body))
        .split('\n')
        .map((s) => s.trim())
        .filter(Boolean);
    if (brSplit.length > 1) return brSplit;

    // 4) 兜底：整段是一行
    const single = decodeEntities(stripInlineTags(body)).trim();
    return single ? [single] : [];
}
```

- `L90-119`：**多行提取**是核心策略实现。三层优先级：
  1. **`<p>` 分段**：每段一行。mermaid 11.x flowchart 多行节点文字就是用 `<p>` 分段。
  2. **`<br>` 切行**：退路。
  3. **整段一行**：最后兜底。
- `L93`：`/^...$/` 用 `\s*` 包外层 div 的空白——XML 标签间有 `\n` 缩进是常态。
- `L98-100`：`while` 循环累积 `<p>` 内容。**注意 `pRe` 是函数内 local**——`/g` flag 的 `lastIndex` 状态不会跨调用泄漏（每次都是新 `RegExp`）。
- `L102-107`：`pMatches` 非空时按 `stripInlineTags` → `split('\n')`（剥内联标签后还可能含 `<br>` 来的换行）→ `decodeEntities` → `trim` → `filter(Boolean)`。`Boolean` 过滤空字符串。
- `L110-114`：`brSplit` 复用 `stripInlineTags` 剥内联标签再按 `\n` 切。**判定 `brSplit.length > 1` 才走 br 分支**——单段无 br 走到兜底。
- `L116-118`：完全没标签的情况下整段是一行。
- ⚠️ **边界**：`<p></p>` 空段落会进 `pMatches` 但被 `filter(Boolean)` 过滤——OK。
- ⚠️ **边界**：外层 div 剥了之后，如果内层还有嵌套 `<div>`（mermaid 不会，但理论可能），`pRe` 不会跨 div 切——会按 `[\s\S]*?` 非贪婪把内层 div 内容也算进 `<p>` 内容。这是个潜在 bug，但 vendored mermaid 11.16.1 不嵌套 div。

```js
function collectStyleSources(innerHtml) {
    // 收集 foreignObject 里所有 div/p 标签的 style 与 class（越靠前越优先）
    const sources = [];
    const tagRe = /<(div|p)\b([^>]*)>/gi;
    let m;
    while ((m = tagRe.exec(innerHtml)) !== null) {
        const styleMatch = m[2].match(/\bstyle\s*=\s*"([^"]*)"/i);
        const classMatch = m[2].match(/\bclass\s*=\s*"([^"]*)"/i);
        sources.push({
            tag: m[1],
            styleStr: styleMatch ? decodeEntities(styleMatch[1]) : null,
            classNames: classMatch ? classMatch[1] : null
        });
    }
    return sources;
}
```

- `L121-136`：收集 foreignObject 内所有 div/p 的 style/class。
  - **`<p>` 也收集**——mermaid 11.x flowchart 节点内 div 没 style 但 p 有（比如 `<div><p style="...">行 1</p><p style="...">行 2</p></div>`）。靠 `<p>` 拿到每行的样式。
  - **className 收集但当前没用**——`pickTextStyle` 只看 styleStr。className 是为未来扩展（解析 mermaid className → 主题色映射）预留。当前实现是**YAGNI 哨兵**。
  - **注意**：`tagRe` 的 `(div|p)` 用捕获组 1 存 tag 名，`m[2]` 是属性字符串。
  - ⚠️ `tagRe` 的 `lastIndex` 在循环里反复前进——`while ((m = tagRe.exec(innerHtml)) !== null)` 是标准累加器模式，每次迭代前移 lastIndex 直到返回 null。

```js
function rootSvgAttrs(svgString) {
    const m = svgString.match(/<svg\b([^>]*)>/i);
    return m ? m[1] : '';
}
```

- `L138-141`：取 SVG 根标签的属性块。**只取第一个 `<svg>` 标签**——SVG 不应该有嵌套 `<svg>`（规范禁止），mermaid 也不会。

```js
function convertForeignObjectToText(svgString) {
    if (typeof svgString !== 'string' || !svgString) return svgString;
    // 没有 foreignObject 直接返回，避免无谓正则扫描
    if (!/<foreignObject\b/i.test(svgString)) return svgString;

    const svgAttrs = rootSvgAttrs(svgString);
    const rootFontFamily = attrOf(svgAttrs, 'font-family');
    const rootFontSize = attrOf(svgAttrs, 'font-size');
    const rootFill = attrOf(svgAttrs, 'fill') || attrOf(svgAttrs, 'color');

    return svgString.replace(FO_BLOCK_RE, (_match, attrs, inner) => {
```

- `L143-153`：入口。
  - `L144-145`：类型守卫。非字符串或空串直接返回原值——**失败回原串**是设计原则（注释里写了"解析失败返回原串，不抛错避免传导"）。
  - `L146-147`：**短路**。没有 foreignObject 直接返回——免去后续所有 `replace` 扫描，对没有节点文字用 XHTML 的图表类型（mindmap、sequence、gitGraph、journey、timeline）零成本。
  - `L149-151`：从 SVG 根拿 font-family / font-size / fill 兜底。`fill || color` 是 CSS 优先 fill、SVG 属性则 fill 优先——**优先 fill**。
  - `L153`：`replace` 回调。`_match` 是完整匹配的 `<foreignObject>...</foreignObject>`，`attrs` 是属性块，`inner` 是 inner HTML。

```js
        const x = parseFloat(attrOf(attrs, 'x') || '0') || 0;
        const y = parseFloat(attrOf(attrs, 'y') || '0') || 0;
        const w = parseFloat(attrOf(attrs, 'width') || '0') || 0;
        const h = parseFloat(attrOf(attrs, 'height') || '0') || 0;
```

- `L154-157`：解析外框。`parseFloat(x) || 0` 双重兜底：`'0'` 转 0 是预期，缺失 / `NaN` / `''` 都归 0。**未指定 width/height 视为 0**。

```js
        const lines = extractLines(inner);
        if (lines.length === 0) return ''; // 空 foreignObject 直接剔除
```

- `L159-160`：**空 foreignObject 直接删除**。`replace` 返回空串就相当于把这一段从 SVG 里抹掉——`mermaid` 偶尔会生成空文字节点（边标签、placeholder），删了比保留空 `<text>` 更干净。

```js
        // 字体属性：优先 foreignObject 内部样式，其次 SVG 根属性，再回退默值
        const styleSources = collectStyleSources(inner);
        const picked = pickTextStyle(styleSources);
        const fontFamily = picked.fontFamily || rootFontFamily || 'Arial';
        const fontSize = parseFloat(picked.fontSize || rootFontSize) || 14;
        const fill = picked.color || rootFill || '#333333';
        const fontWeight = picked.fontWeight || 'normal';
```

- `L162-168`：字体属性三级回退：**内 div/p style → SVG 根属性 → 默值**。
  - `fontFamily` 默值 `'Arial'`：resvg 加载了思源黑体后，`'Arial'` 在 resvg 的字体匹配里**也命中思源黑体**（resvg 看 `defaultFontFamily` 的回退链）——但**更稳的是写 `Source Han Sans SC`**。这是**已知简化**。
  - `fontSize` 默值 `14`——mermaid 11.x flowchart 节点默认 14px。
  - `fill` 默值 `#333333`——mermaid 节点默认深灰色。
  - `fontWeight` 默值 `'normal'`。

```js
        // 几何分两种情形：
        //
        // (1) box-in-fo：FO 自带 width>0 && height>0（如手写 SVG / 旧版 mermaid），
        //     文本盒由 FO 自己的 (x,y,w,h) 决定 → 中心对齐 FO 中心。
        //
        // (2) real mermaid 11.16.1：FO 是 `<foreignObject width="0" height="0">` 的
        //     占位容器，文本位置由父 `<g class="label" transform="translate(0,0)">`
        //     与更外层 `<g class="node default" transform="translate(...)">` 决定。
        //     此时我们只输出父 <g> 局部坐标内的居中文本（cx=0，baseline 按 fontSize
        //     与行数居中），让父级 transform 把整组文字移到根坐标。
        //
        // 不统一处理的原因：(1) 与 (2) 的几何参照系不同——前者的 (x,y,w,h) 是 SVG
        // 根坐标，后者是父 g 局部坐标；混用会让 text 跑到错的根坐标位置。
        const lineHeight = Math.round(fontSize * 1.2);
        const totalHeight = lineHeight * lines.length;
        const foHasBox = w > 0 && h > 0;

        let cx, firstBaselineY;
        if (foHasBox) {
            cx = round(x + w / 2);
            firstBaselineY = round(y + (h - totalHeight) / 2 + fontSize * 0.85);
        } else {
            // 父 g 局部坐标内居中：text 视觉中心 = (0, 0)
            // 单行 baseline ≈ fontSize * 0.25（让 ascent+descent 包住 0）
            // 多行第一行 baseline ≈ -totalHeight/2 + fontSize * 0.85（顶对齐 + ascent）
            cx = 0;
            firstBaselineY = round(-totalHeight / 2 + fontSize * 0.85);
        }
```

- `L170-197`：**几何是核心难点**。注释里把两种情形讲透了：
  - **情形 (1) box-in-fo**：`w>0 && h>0` 的 FO。text 的 (x,y) 在 SVG 根坐标，中心对齐 FO 中心。`firstBaselineY = y + (h-totalHeight)/2 + fontSize*0.85`——`fontSize*0.85` 是 ascent 近似（典型字体 ascent 占字号的 75%~85%）。把"顶到中间 + ascent"作为 baseline 是 SVG `<text>` 的标准做法。
  - **情形 (2) real mermaid**：FO 的 w=h=0，仅是占位容器。**真正的位置由父 `<g class="label" transform="...">` 的 transform 决定**。我们只输出**父 g 局部坐标内**的居中文本（cx=0，cy=0 附近），让父级 transform 把它移到根坐标。
    - 注释里**漏掉了"单行"分支的实际使用**——实际代码 `firstBaselineY = -totalHeight/2 + fontSize*0.85` 对单行退化为 `fontSize*0.85 - fontSize*1.2/2 ≈ fontSize*0.25`，和注释里"单行 baseline ≈ fontSize*0.25"一致——是同一个公式退化的结果。
  - `lineHeight = fontSize * 1.2`：1.2 是经验值（mermaid 11.x 的 CSS `line-height: 1.2`）。`Math.round` 避免浮点。
  - ⚠️ **字体度量估算**：`fontSize * 0.85` 假设思源黑体的 ascent 是字号的 85%——但**真实度量是字体元数据里的 `sTypoAscender / unitsPerEm`**。思源黑体的真实 ascent 比例约 88%。差异 3% 在 14px 上是 0.42 像素，肉眼几乎不可见，但**理论上是估算**。resvg 渲染时使用的真实度量**与 baseline 偏移**可能造成微小错位。
  - ⚠️ **未支持 `text-anchor` 之外的锚定**：`text-anchor="middle"` 永远用——不考虑 `<div>` 的 `text-align: right` 之类。mermaid 11.x 默认全部居中，无问题。

```js
        const textOpen = (
            `<text x="${cx}" y="${firstBaselineY}" text-anchor="middle"` +
            ` font-family="${escapeAttr(fontFamily)}"` +
            ` font-size="${fontSize}"` +
            ` font-weight="${escapeAttr(fontWeight)}"` +
            ` fill="${escapeAttr(fill)}">`
        );

        if (lines.length === 1) {
            return textOpen + escapeText(lines[0]) + '</text>';
        }

        // 多行：第一行 y 已在 text 上设，后续 tspan 用 dy 累加
        const tspans = lines.map((ln, i) => {
            const dy = i === 0 ? '0' : String(lineHeight);
            return `<tspan x="${cx}" dy="${dy}">${escapeText(ln)}</tspan>`;
        }).join('');
        return textOpen + tspans + '</text>';
    });
}
```

- `L199-217`：构造输出 `<text>` 节点。
  - `textOpen`：开标签字符串。`text-anchor="middle"` 居中对齐 cx。
  - `escapeAttr` / `escapeText` 防御 XSS / XML 注入——mermaid 节点文字可能含 `<`、`>`、`&`。
  - **单行优化**：直接拼接，少一层 `<tspan>`。
  - **多行**：用 `<tspan>` + `dy` 累加。`x="${cx}"` 在每个 tspan 上重复设——SVG `<tspan>` 默认继承父 `<text>` 的 x 但**dy 偏移是相对上一行的 baseline**，所以第一行 tspan `dy="0"` 保持在 text 的 y 上。
  - 这是 SVG 多行文本的**标准模式**，浏览器和 resvg 都支持。
- `L220`：`module.exports = { convertForeignObjectToText }`——单一命名导出。

### 坑与约束

1. **`<p>` 嵌套的 div 跨切**：若 mermaid 输出 `<div><p>行 1</p><p>行 2<div>干扰</div></p></div>`，`pRe` 的 `[\s\S]*?` 非贪婪会从最近的 `</p>` 闭合——理论上不会跨 div 切（`</p>` 必须在 `<div>` 闭合前出现），但**实际解析顺序依赖 DOM 嵌套**——本实现是纯字符串处理，理论上不严格。
2. **字体度量估算**：`fontSize * 0.85` 是经验值，与思源黑体真实 ascent 比例有 ~3% 偏差。14px 上差异 < 0.5px，渲染几乎不可见，但**理论上不精确**。
3. **className 字段采集未使用**：`collectStyleSources` 把 mermaid 的 `class="nodeLabel ..."` 等 className 也存进 `sources` 但 `pickTextStyle` 不用——这是**未消费的预留字段**，YAGNI 哨兵。当前实现里 className 是死字段。
4. **`fontFamily` 默值 `'Arial'` 不一致**：resvg 加载思源黑体 + `defaultFontFamily: 'Source Han Sans SC'` 时，`<text font-family="Arial">` 会**回退到 defaultFontFamily**（因为 `Arial` 不在 resvg 字体表里）。但 resvg 的回退机制是 `defaultFontFamily` 兜底而非自动替换——理论上不严格，等于依赖了 resvg 的隐式行为。**更安全的写法是默值直接写 `'Source Han Sans SC'`**。
5. **`<p>` 不在 FO 顶层时**：`extractLines` 第 1 步剥外层 div 后才在第 2 步找 `<p>`。如果 mermaid 把 `<p>` 直接放 FO 里（无外 div），第 1 步不剥，第 2 步正常找——OK。如果 `<p>` 在 div 内部但有多个 div 兄弟，**第 1 步只剥最外层单个 div**，多 div 嵌套的 case 没处理。
6. **正则贪婪 / 非贪婪边界**：`<foreignObject\b([^>]*)>` 里 `[^>]*` 不跨 `>`。如果属性值含 `>`（理论上属性规范不允许，但 XHTML 允许实体 `&gt;`）会提前结束——本实现依赖"属性值不含字面 `>`"，是 SVG 规范的硬约束。
7. **`<text>` vs `<foreignObject>` z-order**：转换后 `<text>` 替换了 `<foreignObject>` 在 DOM 里的位置。resvg 渲染顺序按 SVG 出现顺序——若 `foreignObject` 在 `<rect>` 之后，转换后 `<text>` 也在 `<rect>` 之后，**与原渲染 z-order 一致**。但若 mermaid 用 `<g>` 嵌套让 text 处于不同层，转换后**平铺**可能改变 z-order。当前 mermaid 11.16.1 不依赖嵌套 z-order，安全。
8. **复制漂移风险**：本文件在 `src/utils/` 与 `public/js/` 几乎完全相同（仅最后几行导出方式不同）——见第三节。**两文件独立修改时极易漂移**。

---

## 三、两份 `svgForeignObjectToText` 的差异

### 1. 实际差异

`diff` 结果：

```
220c220,225
< module.exports = { convertForeignObjectToText };
\ No newline at end of file
---
> // 浏览器端暴露到 window，供 export.js 在 Visio 导出链路里调用。
> // 与服务端 src/utils/svgForeignObjectToText.js 逻辑完全一致（同一份纯函数，
> // 零依赖即可跨 Node / 浏览器复用；保留两份独立文件以避免模块加载链路分支）。
> if (typeof window !== 'undefined') {
>     window.svgForeignObjectToText = { convertForeignObjectToText };
> }
\ No newline at end of file
```

**唯一差异**：`L220`（服务端 vs 前端）。

| 位置 | 服务端 (`src/utils/svgForeignObjectToText.js`) | 前端 (`public/js/svg-foreignobject-to-text.js`) |
|------|-----------------------------------------------|--------------------------------------------------|
| 末行导出 | `module.exports = { convertForeignObjectToText };` | 4 行注释 + `if (typeof window !== 'undefined') { window.svgForeignObjectToText = { convertForeignObjectToText }; }` |

**完全相同**：`L1-219`（核心逻辑、注释、函数定义、全部正则和常量）——逐行 byte-equal。

### 2. 性质判断：**有意分叉，但风险高**

**有意分叉**的证据：
- 前端版的注释明确说"与服务端 ... 逻辑完全一致"，且解释了为什么保留两份独立文件（"避免模块加载链路分支"）。
- 导出方式差异是 **Node CommonJS**（`module.exports`）vs **浏览器全局**（`window.svgForeignObjectToText`）的硬约束——同一个文件不可能用同一种导出方式同时满足两端。
- 前端版用 `if (typeof window !== 'undefined')` 守卫，是典型的"UMD 风格但只覆盖浏览器端"——它**不会在 Node 里跑**（前端 vendored 文件不经 Node 加载）。

**为什么不用单一可复用文件**：注释里写"避免模块加载链路分支"。具体含义：
- 前端是浏览器 `<script>` 直接加载，没 Node `require`。
- 后端 `require()` 的路径已经定死在 `src/services/export.js` 的 `require('../utils/svgForeignObjectToText')`。
- 如果把前端版改为 ES module（`export` 语法）然后让后端用 ESM `import`，需要 Node 14+ + 改 `package.json` `"type": "module"`——会污染整棵依赖树。**为这点复用改全栈 module type 不划算**。
- 如果用 Rollup / esbuild 在 build 时把同一源打包成 CJS + IIFE 两种产物——**项目无构建步骤**（`package.json` 没有 `build` 脚本，纯 `node src/server/index.js` 启动）。引入 build pipeline 是**大改**。

所以**保留两份独立但内容相同的文件是当前约束下的最优解**。

### 3. 风险点（隐患）

#### 3.1 复制漂移风险（**高**）

- 任何对 `convertForeignObjectToText` 逻辑的修改——比如新增图表类型支持、修复 `fontFamily` 默值 bug、调整几何算法——**必须双改**。
- 注释里写"逻辑完全一致"是**声明**，没有强制机制（CI 不 diff 两个文件，测试不验证两者输出相等）。
- 短期内的真实漂移：当前文件确实 byte-equal，但**没有自动化保证**。一旦某天只改了一份，Visio 导出和 PNG 导出的行为会**静默分叉**——Visio 出 bug 看 PNG 是好的，定位非常费时。
- **建议**：加个 `tests/unit/svgForeignObjectDiff.test.js` 启动时读两个文件、按行 diff、`assert.strictEqual`，把"必须 byte-equal 除去尾部导出"写进测试。10 行代码的成本，挡掉未来 N 次回归。

#### 3.2 加载时机差异

- **后端**：`export.js` 在路由 handler 内 `require` —— Node 模块系统缓存，**首次 `require` 时立即执行**模块顶层代码（即 `FO_BLOCK_RE` 等常量定义）。
- **前端**：`public/js/svg-foreignobject-to-text.js` 通过 `<script>` 标签或 dynamic import 加载——**取决于 export.js 何时引用**。`exportModule.exportVisio()` 在 `await import('/vendor/mermaid-to-visio.esm.js?v=0.1.0')` 之后调用 `convertForeignObjectToText`，所以 SVG 文本化的执行时机**晚于** Visio 库的加载。
- 这不是 bug，是**功能上的同步保证**——但意味着前端 SVG 文本化只发生在 Visio 导出路径，**不走 PNG 导出路径**（PNG 走 `POST /api/export/png`，服务端处理）。**前端副本目前只服务 Visio 端**。

#### 3.3 测试覆盖

- `tests/unit/` 下没有针对 `svgForeignObjectToText` 的单测（AGENTS.md 测试约定一节没列它）。**核心几何算法是经验值 + 公式**，缺单测意味着回归只能靠 `tests/export.test.js` 的人眼渲染——肉眼对 0.5px 偏差基本看不出。
- 端到端测试 `tests/manual/visio-export.md` 里有几何核对项，但**不是自动化**。
- **建议**：写一组 fixture（已知 mermaid 11.16.1 输出的 `flowchart` / `stateDiagram-v2` / `classDiagram` 各自截一段 SVG 字符串）走 `convertForeignObjectToText`，断言输出包含预期数量的 `<text>` / `<tspan>`、位置在 ±1px 容忍内。20 行代码。

#### 3.4 `text-anchor` 之外的对齐未支持

- 当前实现固定 `text-anchor="middle"`。mermaid 11.x flowchart 节点文字**默认居中**，没问题。
- 但 mindmap / packet 类型的节点文字可能是**左对齐**——但 mindmap 默认就用 `<text>` 不走 FO，**实际不触发**。
- 未来若 mermaid 升级到左对齐 FO 节点，本实现会**强制居中导致错位**。**需要监控**：升级 mermaid 11.x → 12.x 时回归所有图表类型。

#### 3.5 resvg 不渲染 HTML 标签的根因

注释里写了："resvg-wasm（SVG 1.1 子集实现）直接跳过 foreignObject 子树"。这是 **`prompts/system.txt` 禁止节点文本使用 HTML 标签的根因**——`prompts/system.txt` 写"节点文字使用纯文本"是因为：

1. **mermaid 11.x 的 FO 包装**：即使用户写 `<b>粗体</b>`，mermaid 会塞进 `<foreignObject><div><p>...<b>粗体</b>...</p></div></foreignObject>`。
2. **本 `convertForeignObjectToText` 会剥内联标签**（`stripInlineTags`）——所以 `<b>粗体</b>` 进 resvg 渲染时是 `粗体`（无加粗）。
3. **如果提示词允许任意 HTML**：mermaid 11.x 在某些图表类型会输出 `style` 属性（`color: red` 等），本实现会解析；其他类型可能输出 mjax 数学公式（`<math>` 标签）——`stripInlineTags` 不处理 `<math>` 内的复杂结构，会输出乱码。

**所以**：`prompts/system.txt` 限制节点文字为纯文本，是**简化 PNG 渲染链路的根本**。如果未来想支持富文本（颜色、bold、italic），需要升级 `convertForeignObjectToText` 把内联标签转成 SVG 标签（`<tspan font-weight="bold">` / `<tspan fill="red">`）——这是显著工作。

### 4. 总结

| 维度 | 评估 |
|------|------|
| **设计合理性** | 有意分叉，约束下最优 |
| **当前同步状态** | byte-equal（已 diff 验证） |
| **未来漂移风险** | 高（无自动化保证） |
| **补救成本** | 低（10 行测试即可） |
| **未支持的对齐/富文本** | mermaid 升级时需关注 |
| **测试覆盖** | 缺单测，靠手动渲染 |

---

## 附录：核心公式速查

```
lineHeight      = round(fontSize * 1.2)
totalHeight     = lineHeight * lines.length

FO 有框 (w>0 && h>0):
    cx           = x + w/2
    firstBaselineY = y + (h - totalHeight)/2 + fontSize * 0.85

FO 无框 (mermaid 11.16.1 占位):
    cx           = 0
    firstBaselineY = -totalHeight/2 + fontSize * 0.85

多行 tspan:
    dy[0]        = 0  (继承 text y)
    dy[i>0]      = lineHeight
    x            = cx (每行重置，防累计漂移)
```

## 附录：调用方

| 链路 | 调用方 | 文件 |
|------|--------|------|
| PNG 导出 | `new ExportService().svgToPng(svg, scale, bgColor)` | `src/services/export.js:55` |
| Visio 导出 | `convertForeignObjectToText(svgString)` | `public/js/export.js`（前端孪生副本调用） |
| 入口触发 | `POST /api/export/png` | `src/routes/api.js` |

## 附录：版本/依赖

- `@resvg/resvg-wasm` —— 纯 WASM，零原生依赖。
- `assets/fonts/SourceHanSansSC-Regular.otf` —— 204217 行（≈ 10MB），思源黑体简体 Regular 字重（无 Bold/Italic）。
- 无 build step，无 linter，无单测覆盖 SVG 文本化函数。
