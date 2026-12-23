/**
 * LLM 设置弹层烟雾测试：顶栏设置按钮存在、点击后 GET /api/settings/llm 回填表单、
 * 提交 POST /api/settings/llm 保存成功后关闭弹层。
 */
const { describe, it } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { JSDOM, VirtualConsole } = require('jsdom');

const ROOT = path.join(__dirname, '..', '..');
const html = fs.readFileSync(path.join(ROOT, 'public', 'index.html'), 'utf8');
const tick = () => new Promise((resolve) => setTimeout(resolve, 20));

function loadPage() {
    const errs = [];
    const vc = new VirtualConsole();
    vc.on('jsdomError', (e) => errs.push('[jsdomError] ' + (e.stack || e.message || String(e))));
    vc.on('error', (...m) => errs.push('[error] ' + m.map(String).join(' ')));

    const dom = new JSDOM(html, {
        url: 'http://127.0.0.1:3000/',
        runScripts: 'outside-only',
        pretendToBeVisual: true,
        virtualConsole: vc
    });
    const w = dom.window;
    w.mermaid = {
        initialize() {},
        render: async () => ({ svg: '<svg></svg>' })
    };
    w.navigator.clipboard = { writeText: async () => {} };

    const calls = [];
    let postBody = null;
    const json = (data) => ({ ok: true, status: 200, json: async () => data });
    w.fetch = async (url, init) => {
        const u = String(url);
        calls.push({ url: u, method: (init && init.method) || 'GET' });
        if (u.endsWith('/api/auth/me')) return json({ username: 'tester' });
        if (u.includes('/api/sessions')) return json({ sessions: [] });
        if (u.endsWith('/api/config')) {
            return json({ llm: { model: 'm', temperature: 0.3, maxTokens: 2000 }, auth: { enabled: false } });
        }
        if (u.endsWith('/api/settings/llm')) {
            if (init && (init.method === 'POST' || init.method === 'PATCH')) {
                postBody = JSON.parse(init.body);
                return json({
                    llm: postBody,
                    user: postBody,
                    sources: { base_url: 'user', api_key: 'user', model: 'user' }
                });
            }
            return json({
                llm: { base_url: 'https://stored.example/v1', api_key: 'sk-stored', model: 'stored-model' },
                user: { base_url: 'https://stored.example/v1', api_key: 'sk-stored', model: 'stored-model' },
                sources: { base_url: 'user', api_key: 'user', model: 'user' }
            });
        }
        return json({});
    };
    w.localStorage.setItem('pd_token', 'tester.abc');

    for (const s of ['app.js', 'chat.js', 'mermaid-render.js', 'components.js']) {
        w.eval(fs.readFileSync(path.join(ROOT, 'public', 'js', s), 'utf8'));
    }
    w.document.dispatchEvent(new w.Event('DOMContentLoaded'));
    return { dom, window: w, document: w.document, errs, calls, getPostBody: () => postBody };
}

describe('LLM 设置弹层烟雾测试', () => {
    it('顶栏设置按钮位于登出按钮右侧，初始弹层隐藏', () => {
        const { document } = loadPage();
        const btn = document.getElementById('btn-settings');
        const logout = document.getElementById('btn-logout');
        assert.ok(btn, 'DOM #btn-settings 必须存在');
        assert.equal(logout.nextElementSibling, btn, '设置按钮应紧随登出按钮');
        assert.equal(document.getElementById('settings-mask').hidden, true);
    });

    it('打开弹层回填当前生效配置，提交后 POST 并关闭', async () => {
        const { window: w, document, calls, getPostBody } = loadPage();
        await tick();
        assert.equal(Boolean(w.localStorage.getItem('pd_token')), true);

        document.getElementById('btn-settings').click();
        await tick();
        assert.equal(document.getElementById('settings-mask').hidden, false);
        assert.equal(document.getElementById('settings-base-url').value, 'https://stored.example/v1');
        assert.equal(document.getElementById('settings-api-key').value, 'sk-stored');
        assert.equal(document.getElementById('settings-model').value, 'stored-model');

        document.getElementById('settings-base-url').value = 'https://new.example/v1';
        document.getElementById('settings-api-key').value = 'sk-new';
        document.getElementById('settings-model').value = 'new-model';
        document.getElementById('settings-form').dispatchEvent(new w.Event('submit', { cancelable: true }));
        await tick();

        const post = calls.find((c) => c.url.endsWith('/api/settings/llm') && c.method === 'POST');
        assert.ok(post, '应发出 POST /api/settings/llm');
        assert.deepEqual(getPostBody(), {
            base_url: 'https://new.example/v1',
            api_key: 'sk-new',
            model: 'new-model'
        });
        assert.equal(document.getElementById('settings-mask').hidden, true);
    });

    it('非法 base_url 不提交且保留弹层', async () => {
        const { window: w, document, calls } = loadPage();
        await tick();
        document.getElementById('btn-settings').click();
        await tick();
        document.getElementById('settings-base-url').value = 'ftp://bad';
        document.getElementById('settings-form').dispatchEvent(new w.Event('submit', { cancelable: true }));
        await tick();
        assert.equal(calls.some((c) => c.method === 'POST'), false);
        assert.equal(document.getElementById('settings-mask').hidden, false);
        assert.match(document.getElementById('settings-message').textContent, /http/);
    });
});
