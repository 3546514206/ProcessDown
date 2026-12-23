/**
 * Configuration Loader
 * Loads and validates configuration from environment variables and config files
 */

const fs = require('fs');
const os = require('os');
const path = require('path');

// Required environment variables for LLM configuration
const REQUIRED_ENV_VARS = [
    'LLM_API_BASE_URL',
    'LLM_API_KEY',
    'LLM_MODEL'
];

// 用户级设置文件：~/.processdown/settings.json（隐藏目录，首次保存时创建）。
// web 与 desktop 共用同一文件与字段名，在任一入口保存后另一端重启/刷新即可读到。
const USER_SETTINGS_DIR = path.join(os.homedir(), '.processdown');
const USER_SETTINGS_PATH = path.join(USER_SETTINGS_DIR, 'settings.json');

// LLM 三项配置：json 是设置文件里的字段名，config 是运行期 config.llm 的键，
// env 是对应的环境变量名。
const LLM_FIELDS = [
    { json: 'base_url', config: 'baseUrl', env: 'LLM_API_BASE_URL' },
    { json: 'api_key', config: 'apiKey', env: 'LLM_API_KEY' },
    { json: 'model', config: 'model', env: 'LLM_MODEL' }
];

// Optional environment variables
const OPTIONAL_ENV_VARS = [
    'SERVER_PORT',
    'API_AUTH_KEY',
    'ALLOWED_ORIGINS',
    'LOG_LEVEL',
    'NODE_ENV',
    'REQUEST_TIMEOUT',
    'SESSION_MAX_HISTORY',
    'SESSION_TTL_DAYS',
    'AUTH_TOKEN_TTL_DAYS'
];

/**
 * 读取 ~/.processdown/settings.json 中的 LLM 设置（仅用户自己保存的覆盖项，
 * 缺省字段返回空串表示没有覆盖）。文件缺失/损坏时按无用户设置处理。
 */
function readUserLlmSettings() {
    const empty = { base_url: '', api_key: '', model: '' };
    try {
        if (!fs.existsSync(USER_SETTINGS_PATH)) return empty;
        const data = JSON.parse(fs.readFileSync(USER_SETTINGS_PATH, 'utf-8'));
        const llm = data && typeof data === 'object' && data.llm && typeof data.llm === 'object' ? data.llm : {};
        for (const f of LLM_FIELDS) {
            if (typeof llm[f.json] === 'string') empty[f.json] = llm[f.json];
        }
    } catch (e) {
        console.warn('Warning: Could not read user settings:', e.message);
    }
    return empty;
}

/**
 * 写入用户保存的 LLM 覆盖项。字段值为空串表示清除该字段的覆盖（回落到 .env/环境变量）。
 * 保留 settings.json 中不认识的顶层键与 llm 键，避免覆盖未来新增的配置。
 */
function writeUserLlmSettings(patch) {
    let root = {};
    try {
        if (fs.existsSync(USER_SETTINGS_PATH)) {
            const parsed = JSON.parse(fs.readFileSync(USER_SETTINGS_PATH, 'utf-8'));
            if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) root = parsed;
        }
    } catch (e) {
        console.warn('Warning: Could not parse user settings, overwriting:', e.message);
    }
    const llm = root.llm && typeof root.llm === 'object' && !Array.isArray(root.llm)
        ? { ...root.llm }
        : {};
    for (const f of LLM_FIELDS) {
        if (!(f.json in patch)) continue;
        const value = typeof patch[f.json] === 'string' ? patch[f.json].trim() : '';
        if (value) {
            llm[f.json] = value;
        } else {
            delete llm[f.json];
        }
    }
    root.llm = llm;
    fs.mkdirSync(USER_SETTINGS_DIR, { recursive: true, mode: 0o700 });
    // 先写临时文件再改名，避免写到一半被中断把设置文件留成半截 JSON。
    const tmp = USER_SETTINGS_PATH + '.tmp';
    fs.writeFileSync(tmp, JSON.stringify(root, null, 2) + '\n', { encoding: 'utf-8', mode: 0o600 });
    fs.renameSync(tmp, USER_SETTINGS_PATH);
    return readUserLlmSettings();
}

/**
 * Load .env file if it exists
 * 返回解析出的 .env 键值表（供 LLM 配置按 .env > 环境变量的优先级取值）；
 * 同时仍按原约定只把缺失的键填入 process.env（其它配置项维持环境变量优先）。
 */
function loadEnvFile() {
    const envVars = {};
    const envPath = path.join(process.cwd(), '.env');
    if (fs.existsSync(envPath)) {
        const envContent = fs.readFileSync(envPath, 'utf-8');
        const lines = envContent.split('\n');

        for (const line of lines) {
            const trimmed = line.trim();
            if (!trimmed || trimmed.startsWith('#')) continue;

            const eqIndex = trimmed.indexOf('=');
            if (eqIndex === -1) continue;

            const key = trimmed.substring(0, eqIndex).trim();
            let value = trimmed.substring(eqIndex + 1).trim();

            // Remove quotes if present
            if ((value.startsWith('"') && value.endsWith('"')) ||
                (value.startsWith("'") && value.endsWith("'"))) {
                value = value.slice(1, -1);
            }

            envVars[key] = value;
            if (!process.env[key]) {
                process.env[key] = value;
            }
        }
    }
    return envVars;
}

/**
 * Resolve environment variable references in a string
 * Supports ${VAR_NAME} syntax
 */
function resolveEnvVars(str) {
    if (typeof str !== 'string') return str;
    return str.replace(/\$\{([^}]+)\}/g, (match, varName) => {
        return process.env[varName] || match;
    });
}

/**
 * Parse an environment variable as integer. Returns fallback when the var is
 * unset or non-numeric (parseInt -> NaN). Negative values are preserved
 * (e.g. LLM_MAX_TOKENS=-1 means "no limit"), so ?? cannot be used here since
 * it only guards null/undefined, not NaN.
 */
function envInt(name, fallback) {
    const v = parseInt(process.env[name]);
    return Number.isNaN(v) ? fallback : v;
}

/**
 * Validate required LLM configuration.
 * 缺配置只告警不退出：现在可以在界面右上角“设置”里补填 LLM 三项配置，
 * 服务必须先启动起来才能打开设置页。
 */
function validateConfig(values) {
    const effective = values || {
        baseUrl: process.env.LLM_API_BASE_URL,
        apiKey: process.env.LLM_API_KEY,
        model: process.env.LLM_MODEL
    };
    const missing = [];
    if (!effective.baseUrl) missing.push('LLM_API_BASE_URL');
    if (!effective.apiKey) missing.push('LLM_API_KEY');
    if (!effective.model) missing.push('LLM_MODEL');

    if (missing.length > 0) {
        console.warn('\nWarning: LLM configuration is incomplete:');
        missing.forEach(function(v) { console.warn('   - ' + v); });
        console.warn('\nThe server will still start. Configure them in Settings (右上角设置)');
        console.warn('or in your .env file. See .env.example for reference.\n');
    }

    // Validate URL format
    const baseUrl = effective.baseUrl || '';
    if (baseUrl && !baseUrl.startsWith('http://') && !baseUrl.startsWith('https://')) {
        console.warn('\nWarning: LLM_API_BASE_URL should start with http:// or https://\n');
    }

    console.log('Configuration validated');
}

/**
 * Load configuration from config file and merge with environment variables
 */
function loadConfig() {
    // Load .env file first
    const envFileVars = loadEnvFile();

    // Load additional config from config.json if exists
    const configPath = path.join(process.cwd(), 'config', 'config.json');
    let fileConfig = {};

    if (fs.existsSync(configPath)) {
        try {
            fileConfig = JSON.parse(fs.readFileSync(configPath, 'utf-8'));
        } catch (e) {
            console.warn('Warning: Could not parse config.json:', e.message);
        }
    }

    // LLM 三项按「用户设置 > 项目 .env > 进程环境变量」解析。
    // 其余配置项维持原有约定（环境变量 > .env > config.json > 默认值）。
    const llmBase = { base_url: '', api_key: '', model: '' };
    const llmBaseSources = { base_url: 'none', api_key: 'none', model: 'none' };
    for (const f of LLM_FIELDS) {
        if (envFileVars[f.env]) {
            llmBase[f.json] = envFileVars[f.env];
            llmBaseSources[f.json] = 'env_file';
        } else if (process.env[f.env]) {
            llmBase[f.json] = process.env[f.env];
            llmBaseSources[f.json] = 'env';
        }
    }
    const userLlm = readUserLlmSettings();
    const llmEffective = { baseUrl: '', apiKey: '', model: '' };
    const llmSources = { base_url: 'none', api_key: 'none', model: 'none' };
    for (const f of LLM_FIELDS) {
        if (userLlm[f.json]) {
            llmEffective[f.config] = userLlm[f.json];
            llmSources[f.json] = 'user';
        } else {
            llmEffective[f.config] = llmBase[f.json];
            llmSources[f.json] = llmBaseSources[f.json];
        }
    }
    validateConfig(llmEffective);

    // Build final config object
    const config = {
        server: {
            host: process.env.SERVER_HOST || fileConfig.server?.host || '0.0.0.0',
            port: parseInt(process.env.SERVER_PORT) || fileConfig.server?.port || 3000,
            timeout: parseInt(process.env.REQUEST_TIMEOUT) || fileConfig.server?.timeout || 120
        },
        cors: {
            enabled: true,
            origins: process.env.ALLOWED_ORIGINS
                ? process.env.ALLOWED_ORIGINS.split(',').map(function(o) { return o.trim(); })
                : (fileConfig.cors?.origins || []).map(resolveEnvVars),
            originsSeparator: ','
        },
        rateLimit: {
            enabled: fileConfig.rateLimit?.enabled ?? true,
            maxRequests: fileConfig.rateLimit?.maxRequests || 100,
            windowMs: fileConfig.rateLimit?.windowMs || 60000
        },
        session: {
            // dir 只走 config.json：部署上基本没有改它的需求，少开一个环境变量
            dir: fileConfig.session?.dir || path.join(process.cwd(), 'run', 'session'),
            // maxHistory 计消息条数而非轮数：20 条 = 10 轮（每轮 user + assistant 各一条）
            maxHistory: envInt('SESSION_MAX_HISTORY', fileConfig.session?.maxHistory ?? 20),
            ttlDays: envInt('SESSION_TTL_DAYS', fileConfig.session?.ttlDays ?? 7)
        },
        users: {
            // 用户专有目录：run/users/<username>/ 下存 profile.json 与 sessions/<uuid>/
            // 仅走 config.json，理由同 session.dir
            dir: fileConfig.users?.dir || path.join(process.cwd(), 'run', 'users')
        },
        llm: {
            baseUrl: llmEffective.baseUrl,
            apiKey: llmEffective.apiKey,
            model: llmEffective.model,
            temperature: fileConfig.llm?.temperature || 0.3,
            maxTokens: envInt('LLM_MAX_TOKENS', fileConfig.llm?.maxTokens ?? 2000),
            timeout: envInt('LLM_TIMEOUT', fileConfig.llm?.timeout ?? 120)
        },
        // 供设置页热更新使用：llmBase/llmBaseSources 是去掉用户覆盖后的
        // .env/环境变量结果，清除用户覆盖时回落到这里。
        llmBase,
        llmBaseSources,
        llmSources,
        logging: {
            level: process.env.LOG_LEVEL || fileConfig.logging?.level || 'info',
            maskSensitive: true
        },
        auth: {
            enabled: !!process.env.API_AUTH_KEY,
            apiKey: process.env.API_AUTH_KEY || null,
            // 登录 token 有效期（天）：<=0 表示永不过期。沿用 envInt 以兼容手改的
            // 非 数字 config.json（NaN 回退到默认 7）
            tokenTtlDays: envInt('AUTH_TOKEN_TTL_DAYS', fileConfig.auth?.tokenTtlDays ?? 7)
        },
        health: {
            // LLM reachability probe in /api/health. Disabled by default:
            // in air-gapped setups the LLM may be slow, and probing it on
            // every health check is impractical. Enable explicitly when needed.
            checkLlm: process.env.HEALTH_CHECK_LLM === 'true'
        }
    };

    return config;
}

// Export singleton config
let configInstance = null;

function getConfig() {
    if (!configInstance) {
        configInstance = loadConfig();
    }
    return configInstance;
}

/**
 * 保存设置后刷新运行期 config.llm（LLMService 通过 getter 实时读它，无需重启）。
 */
function refreshLlmFromUserSettings(config) {
    const user = readUserLlmSettings();
    const sources = { base_url: 'none', api_key: 'none', model: 'none' };
    for (const f of LLM_FIELDS) {
        if (user[f.json]) {
            config.llm[f.config] = user[f.json];
            sources[f.json] = 'user';
        } else {
            config.llm[f.config] = (config.llmBase && config.llmBase[f.json]) || '';
            sources[f.json] = (config.llmBaseSources && config.llmBaseSources[f.json]) || 'none';
        }
    }
    config.llmSources = sources;
    return user;
}

/**
 * 给设置页的视图：llm 是当前生效值，user 是用户保存的覆盖项，
 * sources 标明每个字段当前来源（user / env_file / env / none）。
 */
function getLlmSettingsView(config) {
    const user = readUserLlmSettings();
    const sources = { base_url: 'none', api_key: 'none', model: 'none' };
    for (const f of LLM_FIELDS) {
        sources[f.json] = user[f.json]
            ? 'user'
            : ((config.llmBaseSources && config.llmBaseSources[f.json]) || 'none');
    }
    return {
        llm: {
            base_url: config.llm.baseUrl || '',
            api_key: config.llm.apiKey || '',
            model: config.llm.model || ''
        },
        user: {
            base_url: user.base_url || '',
            api_key: user.api_key || '',
            model: user.model || ''
        },
        sources
    };
}

/**
 * 保存用户 LLM 设置并立即生效。patch 中缺省的字段保持原值不变；
 * 显式传空串表示清除该字段的用户覆盖，回落到 .env / 环境变量。
 */
function updateLlmSettings(config, patch) {
    writeUserLlmSettings(patch || {});
    refreshLlmFromUserSettings(config);
    return getLlmSettingsView(config);
}

module.exports = {
    getConfig,
    loadConfig,
    validateConfig,
    readUserLlmSettings,
    updateLlmSettings,
    getLlmSettingsView,
    USER_SETTINGS_PATH
};
