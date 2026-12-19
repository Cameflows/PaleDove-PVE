const THEME_SHORT = 'AuroraStarter';
const THEME_KEY = 'paledove-theme';
const LOCALE_KEY = 'paledove-locale';
const AFF_KEY = 'paledove-aff';

const DICT = {
  'zh-CN': {
    home: '首页',
    store: '云服务器',
    market: '交易市场',
    help: '帮助文档',
    console: '用户控制台',
    admin: '管理后台',
    signIn: '登录',
    signUp: '注册',
    signOut: '退出登录',
    explore: '选购云服务器',
    browseMarket: '逛逛交易市场',
    featured: '精选云服务器',
    allPlans: '全部在售套餐',
    marketShowcase: '交易市场精选',
    imagesShowcase: '支持主流系统镜像',
    viewAll: '查看全部',
    inStock: '现货在售',
    soldOut: '暂时售罄',
    perMonth: '/ 月起',
    orderNow: '立即开通',
    buyNow: '购买',
    viewPing: '拨测详情',
    viewHistory: '成交走势',
    cpu: '处理器',
    mem: '内存',
    disk: '存储',
    bw: '带宽',
    region: '地区',
    renewPrice: '续费价',
    expiresAt: '到期',
    empty: '暂无数据',
    searchPlaceholder: '搜索套餐、地区或关键词…',
    allRegions: '全部地区',
    allTypes: '全部类型',
    sortNewest: '最新上架',
    sortPriceAsc: '价格从低到高',
    sortPriceDesc: '价格从高到低',
    sortExpires: '剩余时长最长',
    verdictNORMAL: 'ICMP 可达',
    verdictABNORMAL: 'IP 异常',
    verdictUNKNOWN: '无法判定',
    marketClosed: '交易市场暂未开放',
    pingTitle: '上架前 ICMP 拨测快照',
    historyTitle: '近 30 天成交价走势',
    close: '关闭',
    builtinSwitch: '切换到内置界面',
    dashTitle: '控制台概览',
    instancesTitle: '我的实例',
    billingTitle: '账单与余额',
    invoicesTitle: '账单发票',
    ticketsTitle: '工单支持',
    accountTitle: '账号信息',
    adminDash: '系统总览',
    adminNodes: '宿主机节点',
    adminInstances: '全部实例',
    adminUsers: '用户管理',
    adminMarket: '交易市场管理',
    adminBilling: '订单与财务',
    adminThemes: '主题管理',
    balance: '账户余额',
    totalInstances: '实例总数',
    runningInstances: '运行中',
    expiringSoon: '即将到期',
    start: '开机',
    stop: '关机',
    restart: '重启',
    payNow: '余额支付',
    cancelBtn: '取消',
    takedown: '下架',
    useDefault: '恢复内置默认主题',
    accountLabel: '用户名或邮箱',
    accountPlaceholder: '请输入用户名或邮箱',
    emailLabel: '电子邮箱',
    emailPlaceholder: 'you@example.com',
    usernameLabel: '用户名',
    usernamePlaceholder: '小写字母开头，3-32 位字母数字下划线',
    passwordLabel: '密码',
    passwordPlaceholder: '至少 8 位密码',
    passwordConfirmLabel: '确认密码',
    passwordMismatch: '两次输入的密码不一致',
    forgotLink: '忘记密码？',
    totpTitle: '两步验证',
    totpDesc: '请输入认证器中的 6 位验证码或一次性恢复码',
    totpPlaceholder: '6 位数字验证码 / 恢复码',
    verifySubmit: '验证并登录',
    backToLogin: '返回登录',
    agreePrefix: '我已阅读并同意',
    terms: '服务条款',
    privacy: '隐私政策',
    agreeRequired: '请先勾选同意服务条款与隐私政策',
    orOauth: '或使用第三方账号继续',
    regClosed: '当前站点暂未开放新用户注册',
    forgotTitle: '找回密码',
    forgotSub: '输入您的注册邮箱，我们将发送密码重置链接。',
    sendResetBtn: '发送重置邮件',
    resetSent: '若该邮箱已注册，重置邮件已发送，请查收收件箱。',
    resetTitle: '设置新密码',
    resetSub: '请为您的账户输入新登录密码。',
    resetSubmitBtn: '保存新密码',
    resetSuccess: '密码已重置成功，请使用新密码登录。',
    verifyEmailTitle: '邮箱验证',
    verifySentNotice: '注册成功！验证链接已发送至您的邮箱，请查收并完成验证后再登录。',
    resendBtn: '重新发送验证邮件',
    resentDone: '验证邮件已重新发送。',
    verifying: '正在验证您的邮箱…',
    verifyOk: '邮箱验证成功！现在可以登录账户。',
  },
  en: {
    home: 'Home',
    store: 'Cloud Store',
    market: 'Marketplace',
    help: 'Docs',
    console: 'Console',
    admin: 'Admin',
    signIn: 'Sign In',
    signUp: 'Sign Up',
    signOut: 'Sign Out',
    explore: 'Browse Cloud Servers',
    browseMarket: 'Explore Marketplace',
    featured: 'Featured Cloud Plans',
    allPlans: 'All Available Plans',
    marketShowcase: 'Marketplace Highlights',
    imagesShowcase: 'Supported OS Images',
    viewAll: 'View all',
    inStock: 'In Stock',
    soldOut: 'Sold Out',
    perMonth: '/ mo',
    orderNow: 'Deploy',
    buyNow: 'Buy',
    viewPing: 'Ping Snapshot',
    viewHistory: 'Price Trend',
    cpu: 'vCPU',
    mem: 'Memory',
    disk: 'Storage',
    bw: 'Bandwidth',
    region: 'Region',
    renewPrice: 'Renewal',
    expiresAt: 'Expires',
    empty: 'No items yet',
    searchPlaceholder: 'Search plans, regions, keywords…',
    allRegions: 'All regions',
    allTypes: 'All types',
    sortNewest: 'Newest',
    sortPriceAsc: 'Price: Low to High',
    sortPriceDesc: 'Price: High to Low',
    sortExpires: 'Longest Remaining',
    verdictNORMAL: 'ICMP Reachable',
    verdictABNORMAL: 'IP Abnormal',
    verdictUNKNOWN: 'Inconclusive',
    marketClosed: 'Marketplace is currently disabled',
    pingTitle: 'Pre-Listing ICMP Ping Snapshot',
    historyTitle: '30-Day Sale Price History',
    close: 'Close',
    builtinSwitch: 'Switch to Built-in UI',
    dashTitle: 'Dashboard',
    instancesTitle: 'Instances',
    billingTitle: 'Billing & Balance',
    invoicesTitle: 'Invoices',
    ticketsTitle: 'Tickets',
    accountTitle: 'Account',
    adminDash: 'Overview',
    adminNodes: 'Nodes',
    adminInstances: 'All Instances',
    adminUsers: 'Users',
    adminMarket: 'Marketplace Admin',
    adminBilling: 'Orders & Billing',
    adminThemes: 'Themes',
    balance: 'Balance',
    totalInstances: 'Instances',
    runningInstances: 'Running',
    expiringSoon: 'Expiring Soon',
    start: 'Start',
    stop: 'Stop',
    restart: 'Restart',
    payNow: 'Pay with Balance',
    cancelBtn: 'Cancel',
    takedown: 'Remove',
    useDefault: 'Restore Built-in Default Theme',
    accountLabel: 'Username or Email',
    accountPlaceholder: 'Enter username or email',
    emailLabel: 'Email',
    emailPlaceholder: 'you@example.com',
    usernameLabel: 'Username',
    usernamePlaceholder: '3-32 lowercase letters, digits, or _',
    passwordLabel: 'Password',
    passwordPlaceholder: 'At least 8 characters',
    passwordConfirmLabel: 'Confirm Password',
    passwordMismatch: 'Passwords do not match',
    forgotLink: 'Forgot password?',
    totpTitle: 'Two-Factor Verification',
    totpDesc: 'Enter the 6-digit authenticator code or recovery code',
    totpPlaceholder: '6-digit code or recovery code',
    verifySubmit: 'Verify & Sign In',
    backToLogin: 'Back to Sign In',
    agreePrefix: 'I have read and agree to the',
    terms: 'Terms',
    privacy: 'Privacy Policy',
    agreeRequired: 'Please accept the Terms and Privacy Policy',
    orOauth: 'Or continue with',
    regClosed: 'New user registration is currently closed',
    forgotTitle: 'Reset Password',
    forgotSub: 'Enter your account email and we will send a reset link.',
    sendResetBtn: 'Send Reset Link',
    resetSent: 'If that email is registered, a reset link has been sent.',
    resetTitle: 'Choose New Password',
    resetSub: 'Enter a new password for your account.',
    resetSubmitBtn: 'Save Password',
    resetSuccess: 'Password updated. You can now sign in.',
    verifyEmailTitle: 'Email Verification',
    verifySentNotice: 'Account created! Please check your inbox and verify your email.',
    resendBtn: 'Resend Verification Email',
    resentDone: 'Verification email resent.',
    verifying: 'Verifying your email…',
    verifyOk: 'Email verified! You can now sign in.',
  },
};

const state = {
  config: null,
  themeSettings: {},
  products: [],
  plans: [],
  images: [],
  me: null,
  locale: localStorage.getItem(LOCALE_KEY) === 'en' ? 'en' : 'zh-CN',
  toast: null,
  // 公开交易市场与文档缓存
  market: { items: [], regions: [], total: 0, q: '', region: '', type: '', sort: 'NEWEST', loaded: false },
  featuredListing: null,
  docs: { categories: [], documents: [], loaded: false },
  docDetail: null,
  modal: null, // { type: 'ping' | 'history', loading: boolean, data: any, title: string }
  // 认证页状态
  authError: '',
  authSuccess: '',
  authBusy: false,
  challenge: '',
  pendingVerifyEmail: '',
  // 控制台数据缓存
  consoleData: { dashboard: null, instances: [], invoices: [], tickets: [], myListings: [], purchases: [] },
  // 后台数据缓存
  adminData: { stats: null, nodes: [], instances: [], users: [], market: [], orders: [], themes: null },
};

(() => {
  const params = new URLSearchParams(window.location.search);
  const aff = params.get('aff');
  if (aff) {
    try { localStorage.setItem(AFF_KEY, aff.trim().slice(0, 16)); } catch { /* ignore */ }
  }
  if (params.get('error')) state.authError = params.get('error') || '';
  if (params.get('challenge')) state.challenge = params.get('challenge') || '';
})();

function applyAppearance(mode) {
  const root = document.documentElement;
  if (mode === 'light' || mode === 'dark') {
    root.setAttribute('data-theme', mode);
    try { localStorage.setItem(THEME_KEY, mode); } catch { /* ignore */ }
  } else {
    root.removeAttribute('data-theme');
    try { localStorage.removeItem(THEME_KEY); } catch { /* ignore */ }
  }
}
applyAppearance(localStorage.getItem(THEME_KEY));

function escapeHtml(value) {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function fmtDate(iso) {
  if (!iso) return '—';
  return String(iso).replace('T', ' ').slice(0, 16);
}

function fmtMem(mb) {
  return mb >= 1024 ? `${(mb / 1024).toFixed(mb % 1024 ? 1 : 0)} GiB` : `${mb} MiB`;
}

function notify(msg, isError = false) {
  state.toast = { msg, isError };
  render();
  setTimeout(() => {
    if (state.toast?.msg === msg) {
      state.toast = null;
      render();
    }
  }, 3200);
}

async function apiGet(path) {
  const res = await fetch(`/api${path}`, {
    credentials: 'same-origin',
    headers: { 'x-locale': state.locale },
  });
  if (res.status === 401) {
    state.me = null;
    return null;
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) throw new Error(data?.message || `HTTP ${res.status}`);
  return data;
}

async function apiMutate(method, path, body) {
  if (document.documentElement.dataset.pdPreview) {
    throw new Error(state.locale === 'en' ? 'Preview is read-only' : '预览模式下不能修改数据');
  }
  const res = await fetch(`/api${path}`, {
    method,
    credentials: 'same-origin',
    headers: {
      'content-type': 'application/json',
      'x-requested-with': 'XMLHttpRequest',
      'x-locale': state.locale,
    },
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error(data.message || `Request failed (${res.status})`);
    err.code = data.error;
    throw err;
  }
  return data;
}

const apiPost = (path, body) => apiMutate('POST', path, body);

function classifyArea(pathname) {
  if (pathname === '/admin' || pathname.startsWith('/admin/')) return 'admin';
  if (['/login', '/register', '/forgot-password', '/reset-password', '/verify-email'].includes(pathname)) return 'auth';
  const legacy = ['/dashboard', '/instances', '/vpc', '/billing', '/invoices', '/invite', '/account',
    '/terminal', '/docs/api', '/transfer', '/activity', '/notifications', '/tickets'];
  if (pathname === '/console' || pathname.startsWith('/console/')
    || legacy.some((p) => pathname === p || pathname.startsWith(p + '/'))) return 'console';
  return 'public';
}

function routeMatches(path, pattern) {
  const rule = pattern.trim();
  if (rule === '/') return path === '/';
  const base = rule.endsWith('/*') ? rule.slice(0, -2) : rule.replace(/\/+$/, '');
  return path === base || path.startsWith(base + '/');
}

function canNavigateInPlace(path) {
  if (/^\/(?:api|themes|__builtin)(?:\/|$)/.test(path)) return false;
  const area = classifyArea(path);
  const rules = state.config?.areaRules;
  const rule = rules?.[area];
  const assigned = rule?.theme || state.config?.areaThemes?.[area];
  if (assigned && assigned !== THEME_SHORT) return false;
  if (rule?.excludeRoutes?.some((r) => routeMatches(path, r))) return false;
  if (rule?.routes?.length && !rule.routes.some((r) => routeMatches(path, r))) return false;
  const current = rules?.[document.documentElement.dataset.pdArea];
  return (current?.entry || 'dist/index.html') === (rule?.entry || 'dist/index.html');
}

function navigateTo(path) {
  const url = new URL(path, window.location.origin);
  if (url.origin !== window.location.origin || !/^https?:$/.test(url.protocol)) return;
  if (!canNavigateInPlace(url.pathname)) {
    window.location.assign(url.href);
    return;
  }
  state.authError = '';
  state.authSuccess = '';
  state.challenge = '';
  state.pendingVerifyEmail = '';
  state.modal = null;
  if (window.location.pathname + window.location.search !== path) {
    window.history.pushState({}, '', path);
  }
  void onRouteEnter();
}

window.addEventListener('popstate', () => {
  state.modal = null;
  void onRouteEnter();
});

function resolveLandingUrl(user) {
  const params = new URLSearchParams(window.location.search);
  const rawNext = params.get('redirect') || params.get('next') || '';
  const fallback = user.role === 'ADMIN' ? '/admin' : '/console/dashboard';
  if (!rawNext.startsWith('/') || rawNext.startsWith('//')) return fallback;
  const isAdminTarget = rawNext === '/admin' || rawNext.startsWith('/admin/');
  if (isAdminTarget !== (user.role === 'ADMIN')) return fallback;
  if (rawNext.startsWith('/login') || rawNext.startsWith('/register')) return fallback;
  return rawNext;
}

function lowestMonthlyPrice(plan) {
  const prices = plan.prices || {};
  if (prices.MONTHLY != null) return Number(prices.MONTHLY);
  const candidates = [
    prices.QUARTERLY != null ? Number(prices.QUARTERLY) / 3 : null,
    prices.SEMIANNUAL != null ? Number(prices.SEMIANNUAL) / 6 : null,
    prices.ANNUAL != null ? Number(prices.ANNUAL) / 12 : null,
  ].filter((v) => v != null && Number.isFinite(v));
  return candidates.length ? Math.min(...candidates) : 0;
}

function applyThemeVisuals() {
  const ts = state.themeSettings || {};
  const root = document.documentElement;
  if (typeof ts.accentColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(ts.accentColor)) {
    root.style.setProperty('--au-accent', ts.accentColor);
  }
  const cols = ['2', '3', '4'].includes(String(ts.cardColumns)) ? String(ts.cardColumns) : '3';
  root.style.setProperty('--au-cols', cols);
  root.setAttribute('data-au-surface', ['glass', 'solid', 'bordered'].includes(ts.surfaceStyle) ? ts.surfaceStyle : 'glass');
  root.setAttribute('data-au-radius', ['sharp', 'rounded', 'pill'].includes(ts.cardRadius) ? ts.cardRadius : 'rounded');

  let styleEl = document.getElementById('au-theme-custom-css');
  const cssText = typeof ts.customCss === 'string' ? ts.customCss.trim() : '';
  if (cssText) {
    if (!styleEl) {
      styleEl = document.createElement('style');
      styleEl.id = 'au-theme-custom-css';
      document.head.appendChild(styleEl);
    }
    styleEl.textContent = cssText;
  } else if (styleEl) {
    styleEl.remove();
  }
}

async function loadMarketList() {
  const m = state.market;
  const qs = new URLSearchParams({
    page: '1',
    pageSize: '24',
    sort: m.sort || 'NEWEST',
    ...(m.region ? { region: m.region } : {}),
    ...(m.type ? { type: m.type } : {}),
    ...(m.q ? { q: m.q } : {}),
  }).toString();
  const data = await apiGet(`/public/market?${qs}`).catch(() => null);
  if (data) {
    m.items = data.items || [];
    m.regions = data.regions || [];
    m.total = data.total || 0;
    m.loaded = true;
  }
}

async function loadDocsList() {
  const data = await apiGet('/public/documents').catch(() => null);
  if (data) {
    state.docs = { categories: data.categories || [], documents: data.documents || [], loaded: true };
  }
}

async function onRouteEnter() {
  const pathname = window.location.pathname;
  const area = classifyArea(pathname);
  document.documentElement.dataset.pdArea = area;

  if (pathname === '/verify-email') {
    await triggerTokenEmailVerify();
    return;
  }

  if (area === 'console') {
    if (!state.me) {
      navigateTo(`/login?redirect=${encodeURIComponent(pathname + window.location.search)}`);
      return;
    }
    if (state.me.role === 'ADMIN') {
      navigateTo('/admin');
      return;
    }
    await loadConsoleRoute(pathname);
    render();
    return;
  }

  if (area === 'admin') {
    if (!state.me) {
      navigateTo(`/login?redirect=${encodeURIComponent(pathname + window.location.search)}`);
      return;
    }
    if (state.me.role !== 'ADMIN') {
      navigateTo('/console/dashboard');
      return;
    }
    await loadAdminRoute(pathname);
    render();
    return;
  }

  if (pathname === '/market') {
    await loadMarketList();
  } else if (pathname === '/' && state.config?.marketEnabled) {
    const [feat] = await Promise.all([
      apiGet('/public/market/featured').catch(() => null),
      state.market.loaded ? Promise.resolve() : loadMarketList(),
    ]);
    state.featuredListing = feat?.listing ?? null;
  } else if (pathname === '/help') {
    await loadDocsList();
  } else if (pathname.startsWith('/help/')) {
    const slug = decodeURIComponent(pathname.slice('/help/'.length));
    state.docDetail = await apiGet(`/public/documents/${encodeURIComponent(slug)}`).catch(() => null);
  } else if (pathname === '/terms' || pathname === '/privacy') {
    const kind = pathname.slice(1);
    state.docDetail = await apiGet(`/public/legal/${kind}`).catch(() => null);
  }
  render();
}

async function loadConsoleRoute(pathname) {
  if (pathname === '/console' || pathname === '/console/dashboard') {
    const [dash, insts] = await Promise.all([
      apiGet('/dashboard').catch(() => null),
      apiGet('/instances').catch(() => []),
    ]);
    state.consoleData.dashboard = dash;
    state.consoleData.instances = Array.isArray(insts) ? insts : (insts?.items || []);
  } else if (pathname.startsWith('/console/instances')) {
    const insts = await apiGet('/instances').catch(() => []);
    state.consoleData.instances = Array.isArray(insts) ? insts : (insts?.items || []);
  } else if (pathname === '/console/marketplace') {
    await loadMarketList();
  } else if (pathname === '/console/marketplace/mine') {
    const [mine, purchases] = await Promise.all([
      apiGet('/market/mine').catch(() => []),
      apiGet('/market/purchases').catch(() => []),
    ]);
    state.consoleData.myListings = Array.isArray(mine) ? mine : [];
    state.consoleData.purchases = Array.isArray(purchases) ? purchases : [];
  } else if (pathname === '/console/billing' || pathname === '/console/invoices') {
    const [inv] = await Promise.all([apiGet('/invoices?page=1&pageSize=20').catch(() => null)]);
    state.consoleData.invoices = inv?.items || [];
  } else if (pathname.startsWith('/console/tickets')) {
    const data = await apiGet('/tickets?page=1&pageSize=20').catch(() => null);
    state.consoleData.tickets = data?.items || [];
  } else if (pathname === '/console/documents') {
    await loadDocsList();
  }
}

async function loadAdminRoute(pathname) {
  if (pathname === '/admin') {
    state.adminData.stats = await apiGet('/admin/stats').catch(() => null);
  } else if (pathname.startsWith('/admin/nodes')) {
    const nodes = await apiGet('/admin/nodes').catch(() => []);
    state.adminData.nodes = Array.isArray(nodes) ? nodes : [];
  } else if (pathname.startsWith('/admin/instances')) {
    const data = await apiGet('/admin/instances?page=1&pageSize=30').catch(() => null);
    state.adminData.instances = data?.items || [];
  } else if (pathname.startsWith('/admin/users')) {
    const data = await apiGet('/admin/users?page=1&pageSize=30').catch(() => null);
    state.adminData.users = data?.items || [];
  } else if (pathname.startsWith('/admin/market')) {
    const data = await apiGet('/admin/market?page=1&pageSize=30').catch(() => null);
    state.adminData.market = data?.items || [];
  } else if (pathname.startsWith('/admin/billing')) {
    const data = await apiGet('/admin/orders?page=1&pageSize=30').catch(() => null);
    state.adminData.orders = data?.items || [];
  } else if (pathname.startsWith('/admin/themes')) {
    state.adminData.themes = await apiGet('/admin/themes').catch(() => null);
  }
}

async function triggerTokenEmailVerify() {
  const token = new URLSearchParams(window.location.search).get('token');
  if (!token) { render(); return; }
  const t = DICT[state.locale] || DICT['zh-CN'];
  state.authBusy = true;
  state.authError = '';
  state.authSuccess = t.verifying;
  render();
  try {
    await apiPost('/auth/verify-email', { token });
    state.authSuccess = t.verifyOk;
  } catch (err) {
    state.authSuccess = '';
    state.authError = err.message;
  } finally {
    state.authBusy = false;
    render();
  }
}

function renderMarketCard(listing, t, currency, inConsole) {
  const verdict = listing.ping?.verdict;
  const badgeCls = verdict === 'NORMAL' ? 'ok' : verdict === 'ABNORMAL' ? 'danger' : '';
  const verdictLabel = verdict ? (t[`verdict${verdict}`] || verdict) : '—';
  const chips = (listing.ping?.fastest || [])
    .map((f) => `<span class="au-chip">${escapeHtml(f.province)}${escapeHtml(f.isp)}/${Math.round(f.latency)}ms</span>`)
    .join('');

  return `
    <article class="au-card">
      <div class="au-card-head">
        <div>
          <h3>${escapeHtml(listing.plan || listing.type)}</h3>
          <div style="font-size:12px;color:var(--au-muted)">${escapeHtml(listing.region)} · ${escapeHtml(listing.product?.name || '')}</div>
        </div>
        ${listing.ping ? `<span class="au-badge ${badgeCls}">${escapeHtml(verdictLabel)}</span>` : ''}
      </div>
      ${chips ? `<div class="au-chips">${chips}</div>` : ''}
      <ul class="au-specs">
        <li><span>${t.cpu} / ${t.mem} / ${t.disk}</span><strong>${listing.cpu}C · ${fmtMem(listing.memory)} · ${listing.disk}G</strong></li>
        <li><span>${t.bw}</span><strong>${listing.bandwidthOut} Mbps</strong></li>
        <li><span>${t.renewPrice}</span><strong>${escapeHtml(currency)}${escapeHtml(listing.renewPrice)} / ${escapeHtml(listing.billingCycle)}</strong></li>
        <li><span>${t.expiresAt}</span><strong>${fmtDate(listing.expiresAt)}</strong></li>
      </ul>
      <div class="au-price">
        <strong>${escapeHtml(currency)}${escapeHtml(listing.price)}</strong>
        <div style="display:flex;gap:6px;flex-wrap:wrap">
          ${listing.ping ? `<button type="button" class="au-btn au-btn-sm" data-ping-id="${listing.id}" data-ping-title="${escapeHtml(listing.plan || listing.region)}">${t.viewPing}</button>` : ''}
          <button type="button" class="au-btn au-btn-sm" data-history-id="${listing.id}" data-history-title="${escapeHtml(listing.plan || listing.region)}">${t.viewHistory}</button>
          ${
            !listing.mine && state.me?.role !== 'ADMIN'
              ? inConsole || state.me
                ? `<button type="button" class="au-btn au-btn-primary au-btn-sm" data-buy-listing="${listing.id}">${t.buyNow}</button>`
                : `<button type="button" class="au-btn au-btn-primary au-btn-sm" data-spa="/login?redirect=${encodeURIComponent('/market')}">${t.buyNow}</button>`
              : ''
          }
        </div>
      </div>
    </article>
  `;
}

function renderMarketPage(t, cfg, inConsole = false) {
  if (!cfg.marketEnabled) {
    return `<div class="au-card" style="text-align:center;padding:40px">${t.marketClosed}</div>`;
  }
  const currency = cfg.currency || '¥';
  const m = state.market;
  const regionOpts = [`<option value="">${t.allRegions}</option>`, ...m.regions.map((r) => `<option value="${escapeHtml(r)}" ${m.region === r ? 'selected' : ''}>${escapeHtml(r)}</option>`)].join('');
  const cards = m.items.length
    ? `<div class="au-grid">${m.items.map((l) => renderMarketCard(l, t, currency, inConsole)).join('')}</div>`
    : `<div class="au-card" style="text-align:center;color:var(--au-muted);padding:36px">${t.empty}</div>`;

  return `
    <div class="au-toolbar">
      <input class="au-input" id="au-m-search" style="flex:1;min-width:180px" value="${escapeHtml(m.q)}" placeholder="${t.searchPlaceholder}" />
      <select class="au-select" id="au-m-region">${regionOpts}</select>
      <select class="au-select" id="au-m-type">
        <option value="">${t.allTypes}</option>
        <option value="LXC_NAT" ${m.type === 'LXC_NAT' ? 'selected' : ''}>LXC NAT</option>
        <option value="KVM_NAT" ${m.type === 'KVM_NAT' ? 'selected' : ''}>KVM NAT</option>
        <option value="KVM_IPV4" ${m.type === 'KVM_IPV4' ? 'selected' : ''}>KVM IPv4</option>
      </select>
      <select class="au-select" id="au-m-sort">
        <option value="NEWEST" ${m.sort === 'NEWEST' ? 'selected' : ''}>${t.sortNewest}</option>
        <option value="PRICE_ASC" ${m.sort === 'PRICE_ASC' ? 'selected' : ''}>${t.sortPriceAsc}</option>
        <option value="PRICE_DESC" ${m.sort === 'PRICE_DESC' ? 'selected' : ''}>${t.sortPriceDesc}</option>
        <option value="EXPIRES_DESC" ${m.sort === 'EXPIRES_DESC' ? 'selected' : ''}>${t.sortExpires}</option>
      </select>
      <button type="button" class="au-btn au-btn-primary au-btn-sm" id="au-m-apply">${t.viewAll}</button>
    </div>
    ${cards}
  `;
}

function renderPublicBody(pathname, t, cfg, ts) {
  const currency = cfg.currency || '¥';
  const consoleUrl = state.me ? (state.me.role === 'ADMIN' ? '/admin' : '/console/dashboard') : '/login';

  if (pathname === '/market') {
    return `
      <main class="au-section au-container">
        <div class="au-section-head">
          <h2>${t.market}</h2>
          <span class="au-badge">${state.market.total}</span>
        </div>
        ${renderMarketPage(t, cfg, false)}
      </main>
    `;
  }

  if (pathname === '/help') {
    const docs = state.docs.documents || [];
    return `
      <main class="au-section au-container">
        <div class="au-section-head"><h2>${t.help}</h2></div>
        <div class="au-grid">
          ${docs.length ? docs.map((d) => `
            <article class="au-card">
              <h3>${escapeHtml(d.title)}</h3>
              <p style="font-size:13px;color:var(--au-muted)">${escapeHtml((d.summary || '').slice(0, 120))}</p>
              <div class="au-price">
                <span style="font-size:12px;color:var(--au-muted)">${fmtDate(d.updatedAt)}</span>
                <button type="button" class="au-btn au-btn-sm" data-spa="/help/${encodeURIComponent(d.slug)}">${t.viewAll}</button>
              </div>
            </article>
          `).join('') : `<div class="au-card">${t.empty}</div>`}
        </div>
      </main>
    `;
  }

  if (pathname.startsWith('/help/') || pathname === '/terms' || pathname === '/privacy') {
    const doc = state.docDetail;
    return `
      <main class="au-section au-container">
        <div class="au-section-head">
          <h2>${escapeHtml(doc?.title || (pathname === '/terms' ? t.terms : pathname === '/privacy' ? t.privacy : t.help))}</h2>
          <button type="button" class="au-btn au-btn-sm" data-spa="/help">${t.help}</button>
        </div>
        <div class="au-prose">${escapeHtml(doc?.content || t.empty)}</div>
      </main>
    `;
  }

  const isStoreRoute = pathname.startsWith('/store');
  const productMap = new Map(state.products.map((p) => [p.id, p]));
  const allowedProducts = Array.isArray(ts.featuredProducts) && ts.featuredProducts.length ? new Set(ts.featuredProducts) : null;
  const featuredPlans = Array.isArray(ts.featuredPlans) && ts.featuredPlans.length ? new Set(ts.featuredPlans) : null;
  const showSoldOut = ts.showSoldOut !== false;

  const visiblePlans = state.plans.filter((plan) => {
    if (!showSoldOut && plan.stockLeft === 0) return false;
    if (allowedProducts && !allowedProducts.has(plan.productId)) return false;
    if (!isStoreRoute && featuredPlans && !featuredPlans.has(plan.id)) return false;
    return true;
  });

  const planCardsHtml = visiblePlans.length
    ? visiblePlans.map((plan) => {
        const prod = productMap.get(plan.productId);
        const soldOut = plan.stockLeft === 0;
        const price = lowestMonthlyPrice(plan).toFixed(2);
        const buyTarget = state.me ? `/console/store?plan=${plan.id}` : `/login?redirect=${encodeURIComponent(`/console/store?plan=${plan.id}`)}`;
        return `
          <article class="au-card">
            <div class="au-card-head">
              <div>
                <h3>${escapeHtml(plan.name)}</h3>
                <div style="font-size:12px;color:var(--au-muted)">${escapeHtml(prod?.name || '')}</div>
              </div>
              <span class="au-badge ${soldOut ? '' : 'ok'}">${soldOut ? t.soldOut : t.inStock}</span>
            </div>
            <ul class="au-specs">
              <li><span>${t.cpu}</span><strong>${plan.cpu} Core</strong></li>
              <li><span>${t.mem}</span><strong>${fmtMem(plan.memory)}</strong></li>
              <li><span>${t.disk}</span><strong>${plan.disk} GiB</strong></li>
              <li><span>${t.bw}</span><strong>${plan.bandwidthOut} Mbps</strong></li>
            </ul>
            <div class="au-price">
              <div><strong>${escapeHtml(currency)}${price}</strong> <span style="font-size:12px;color:var(--au-muted)">${t.perMonth}</span></div>
              <a class="au-btn au-btn-primary au-btn-sm" href="${buyTarget}">${t.orderNow}</a>
            </div>
          </article>
        `;
      }).join('')
    : `<div class="au-card" style="text-align:center;color:var(--au-muted)">${t.empty}</div>`;

  const heroStyle = ['centered', 'split', 'minimal'].includes(ts.heroStyle) ? ts.heroStyle : 'split';
  const featuredCard = state.featuredListing || state.market.items[0] || null;
  const heroHtml = !isStoreRoute ? `
    <section class="au-hero style-${heroStyle} au-container">
      <div>
        <h1>${escapeHtml(ts.heroHeadline || cfg.siteName || 'PaleDove')}</h1>
        <p>${escapeHtml(ts.heroSubtitle || cfg.customDescription || '')}</p>
        <div class="au-hero-actions">
          <button type="button" class="au-btn au-btn-primary" data-spa="/store">${t.explore}</button>
          ${cfg.marketEnabled ? `<button type="button" class="au-btn" data-spa="/market">${t.browseMarket}</button>` : ''}
          ${state.me ? `<button type="button" class="au-btn" data-spa="${consoleUrl}">${state.me.role === 'ADMIN' ? t.admin : t.console}</button>` : `<button type="button" class="au-btn" data-spa="/register">${t.signUp}</button>`}
        </div>
      </div>
      ${heroStyle === 'split' ? `
        <div class="au-hero-panel">
          <div class="au-card-head">
            <strong>${featuredCard ? t.marketShowcase : t.featured}</strong>
            <span class="au-badge ok">${state.plans.length} Plans</span>
          </div>
          ${featuredCard ? `
            <div style="font-size:15px;font-weight:700">${escapeHtml(featuredCard.plan || featuredCard.type)} · ${escapeHtml(featuredCard.region)}</div>
            <div style="font-size:13px;color:var(--au-muted)">${featuredCard.cpu}C / ${fmtMem(featuredCard.memory)} / ${featuredCard.disk}G · ${escapeHtml(currency)}${escapeHtml(featuredCard.price)}</div>
            <button type="button" class="au-btn au-btn-primary au-btn-sm" data-spa="/market">${t.browseMarket}</button>
          ` : `
            <div style="font-size:13px;color:var(--au-muted)">${escapeHtml(cfg.siteName || 'PaleDove')} · ${state.products.length} Products · ${state.images.length} Images</div>
          `}
        </div>
      ` : ''}
    </section>
  ` : '';

  const marketSection = !isStoreRoute && cfg.marketEnabled && ts.showMarketSection !== false ? `
    <section class="au-section au-container">
      <div class="au-section-head">
        <h2>${t.marketShowcase}</h2>
        <button type="button" class="au-btn au-btn-sm" data-spa="/market">${t.viewAll}</button>
      </div>
      <div class="au-grid">
        ${state.market.items.slice(0, 3).map((l) => renderMarketCard(l, t, currency, false)).join('') || `<div class="au-card">${t.empty}</div>`}
      </div>
    </section>
  ` : '';

  const imagesSection = !isStoreRoute && ts.showImagesSection !== false && state.images.length ? `
    <section class="au-section au-container">
      <div class="au-section-head"><h2>${t.imagesShowcase}</h2></div>
      <div class="au-chips">
        ${state.images.map((img) => `<span class="au-chip">${escapeHtml(img.name)}</span>`).join('')}
      </div>
    </section>
  ` : '';

  return `
    ${heroHtml}
    <main class="au-section au-container">
      <div class="au-section-head">
        <h2>${isStoreRoute ? t.allPlans : t.featured}</h2>
        ${!isStoreRoute ? `<button type="button" class="au-btn au-btn-sm" data-spa="/store">${t.viewAll}</button>` : ''}
      </div>
      <div class="${visiblePlans.length ? 'au-grid' : ''}">${planCardsHtml}</div>
    </main>
    ${marketSection}
    ${imagesSection}
  `;
}

function renderConsoleShell(pathname, t, cfg, ts) {
  const currency = cfg.currency || '¥';
  const nav = [
    ['/console/dashboard', t.dashTitle],
    ['/console/instances', t.instancesTitle],
    ...(cfg.marketEnabled ? [['/console/marketplace', t.market], ['/console/marketplace/mine', '我的上架']] : []),
    ['/console/invoices', t.invoicesTitle],
    ['/console/tickets', t.ticketsTitle],
    ['/console/documents', t.help],
    ['/console/account', t.accountTitle],
  ];

  let main = '';
  if (pathname === '/console' || pathname === '/console/dashboard') {
    const dash = state.consoleData.dashboard;
    main = `
      <div>
        <h2 style="font-size:20px">${t.dashTitle}</h2>
        <p style="font-size:13px;color:var(--au-muted)">${escapeHtml(ts.consoleWelcome || '')}</p>
      </div>
      <div class="au-grid-4">
        <div class="au-stat"><div class="au-stat-label">${t.balance}</div><div class="au-stat-val">${escapeHtml(currency)}${escapeHtml(dash?.balance ?? state.me?.balance ?? '0.00')}</div></div>
        <div class="au-stat"><div class="au-stat-label">${t.totalInstances}</div><div class="au-stat-val">${dash?.instances?.total ?? state.consoleData.instances.length}</div></div>
        <div class="au-stat"><div class="au-stat-label">${t.runningInstances}</div><div class="au-stat-val">${dash?.instances?.running ?? 0}</div></div>
        <div class="au-stat"><div class="au-stat-label">${t.expiringSoon}</div><div class="au-stat-val">${dash?.instances?.expiringSoon ?? 0}</div></div>
      </div>
      ${renderInstanceTable(state.consoleData.instances, t, false)}
    `;
  } else if (pathname.startsWith('/console/instances')) {
    main = `<div class="au-section-head"><h2>${t.instancesTitle}</h2><button type="button" class="au-btn au-btn-primary au-btn-sm" data-spa="/store">${t.explore}</button></div>${renderInstanceTable(state.consoleData.instances, t, false)}`;
  } else if (pathname === '/console/marketplace') {
    main = `<div class="au-section-head"><h2>${t.market}</h2></div>${renderMarketPage(t, cfg, true)}`;
  } else if (pathname === '/console/marketplace/mine') {
    const rows = state.consoleData.myListings || [];
    main = `
      <div class="au-section-head"><h2>${t.market}</h2></div>
      <div class="au-table-wrap"><table class="au-table">
        <thead><tr><th>ID</th><th>${t.region}</th><th>Price</th><th>Status</th><th>${t.expiresAt}</th></tr></thead>
        <tbody>${rows.length ? rows.map((r) => `<tr><td>#${r.id}</td><td>${escapeHtml(r.region || '—')}</td><td>${escapeHtml(currency)}${escapeHtml(r.price)}</td><td><span class="au-badge">${escapeHtml(r.status)}</span></td><td>${fmtDate(r.createdAt)}</td></tr>`).join('') : `<tr><td colspan="5" style="text-align:center;color:var(--au-muted)">${t.empty}</td></tr>`}</tbody>
      </table></div>
    `;
  } else if (pathname === '/console/billing' || pathname === '/console/invoices') {
    const rows = state.consoleData.invoices || [];
    main = `
      <div class="au-section-head"><h2>${t.invoicesTitle}</h2><span class="au-badge ok">${t.balance}: ${escapeHtml(currency)}${escapeHtml(state.me?.balance ?? '0.00')}</span></div>
      <div class="au-table-wrap"><table class="au-table">
        <thead><tr><th>No</th><th>Type</th><th>Amount</th><th>Status</th><th>Action</th></tr></thead>
        <tbody>${rows.length ? rows.map((inv) => `
          <tr>
            <td>${escapeHtml(inv.no)}</td>
            <td>${escapeHtml(inv.type)}</td>
            <td>${escapeHtml(currency)}${escapeHtml(inv.total)}</td>
            <td><span class="au-badge ${inv.status === 'PAID' ? 'ok' : inv.status === 'PENDING' ? 'warn' : ''}">${escapeHtml(inv.status)}</span></td>
            <td>${inv.status === 'PENDING' ? `<button type="button" class="au-btn au-btn-primary au-btn-sm" data-pay-invoice="${inv.id}">${t.payNow}</button> <button type="button" class="au-btn au-btn-sm" data-cancel-invoice="${inv.id}">${t.cancelBtn}</button>` : '—'}</td>
          </tr>
        `).join('') : `<tr><td colspan="5" style="text-align:center;color:var(--au-muted)">${t.empty}</td></tr>`}</tbody>
      </table></div>
    `;
  } else if (pathname.startsWith('/console/tickets')) {
    const rows = state.consoleData.tickets || [];
    main = `
      <div class="au-section-head"><h2>${t.ticketsTitle}</h2></div>
      <div class="au-table-wrap"><table class="au-table">
        <thead><tr><th>No</th><th>Subject</th><th>Status</th><th>Updated</th></tr></thead>
        <tbody>${rows.length ? rows.map((tk) => `<tr><td>${escapeHtml(tk.no)}</td><td>${escapeHtml(tk.subject)}</td><td><span class="au-badge">${escapeHtml(tk.status)}</span></td><td>${fmtDate(tk.updatedAt)}</td></tr>`).join('') : `<tr><td colspan="4" style="text-align:center;color:var(--au-muted)">${t.empty}</td></tr>`}</tbody>
      </table></div>
    `;
  } else if (pathname === '/console/documents') {
    const docs = state.docs.documents || [];
    main = `<div class="au-section-head"><h2>${t.help}</h2></div><div class="au-grid">${docs.map((d) => `<article class="au-card"><h3>${escapeHtml(d.title)}</h3><button type="button" class="au-btn au-btn-sm" data-spa="/help/${encodeURIComponent(d.slug)}">${t.viewAll}</button></article>`).join('') || `<div class="au-card">${t.empty}</div>`}</div>`;
  } else {
    main = `
      <div class="au-card" style="max-width:520px">
        <h3>${t.accountTitle}</h3>
        <ul class="au-specs">
          <li><span>Username</span><strong>${escapeHtml(state.me?.username)}</strong></li>
          <li><span>Email</span><strong>${escapeHtml(state.me?.email)}</strong></li>
          <li><span>${t.balance}</span><strong>${escapeHtml(currency)}${escapeHtml(state.me?.balance ?? '0.00')}</strong></li>
        </ul>
      </div>
    `;
  }

  return `
    <div class="au-shell">
      <aside class="au-sidebar">
        <a class="au-brand" href="/" data-spa="/">
          <img src="${escapeHtml(cfg.icon || '/logo.png')}" alt="" />
          <span>${escapeHtml(cfg.siteName || 'PaleDove')}</span>
        </a>
        <nav class="au-side-nav">
          ${nav.map(([to, label]) => `<button type="button" class="au-side-item ${pathname === to ? 'active' : ''}" data-spa="${to}">${label}</button>`).join('')}
        </nav>
        <div class="au-side-footer">
          <a class="au-btn au-btn-sm" href="/__builtin${escapeHtml(pathname)}">${t.builtinSwitch}</a>
          <button type="button" class="au-btn au-btn-danger au-btn-sm" id="au-logout-btn">${t.signOut}</button>
        </div>
      </aside>
      <div class="au-shell-main">
        <header class="au-topbar">
          <strong>${escapeHtml(state.me?.username || '')}</strong>
          <div class="au-links">
            <button type="button" class="au-link" data-spa="/">${t.home}</button>
            <button type="button" class="au-link" id="au-lang">${state.locale === 'en' ? '中文' : 'EN'}</button>
            <button type="button" class="au-link" id="au-theme">◐</button>
          </div>
        </header>
        <main class="au-content">${main}</main>
      </div>
    </div>
  `;
}

function renderInstanceTable(instances, t, isAdmin) {
  return `
    <div class="au-table-wrap">
      <table class="au-table">
        <thead><tr><th>ID</th><th>Hostname</th><th>${t.region}</th><th>Spec</th><th>Status</th><th>Action</th></tr></thead>
        <tbody>
          ${instances.length ? instances.map((inst) => `
            <tr>
              <td>#${inst.id}</td>
              <td><strong>${escapeHtml(inst.hostname)}</strong></td>
              <td>${escapeHtml(inst.region || '—')}</td>
              <td>${inst.cpu}C / ${fmtMem(inst.memory)} / ${inst.disk}G</td>
              <td><span class="au-badge ${inst.status === 'RUNNING' ? 'ok' : inst.status === 'ERROR' ? 'danger' : ''}">${escapeHtml(inst.status)}</span></td>
              <td style="display:flex;gap:6px;flex-wrap:wrap">
                ${!isAdmin ? `
                  <button type="button" class="au-btn au-btn-sm" data-power="${inst.id}:start">${t.start}</button>
                  <button type="button" class="au-btn au-btn-sm" data-power="${inst.id}:stop">${t.stop}</button>
                  <button type="button" class="au-btn au-btn-sm" data-power="${inst.id}:restart">${t.restart}</button>
                ` : `<a class="au-btn au-btn-sm" href="/__builtin/admin/instances/${inst.id}">${t.viewAll}</a>`}
              </td>
            </tr>
          `).join('') : `<tr><td colspan="6" style="text-align:center;color:var(--au-muted)">${t.empty}</td></tr>`}
        </tbody>
      </table>
    </div>
  `;
}

function renderAdminShell(pathname, t, cfg, ts) {
  const currency = cfg.currency || '¥';
  const nav = [
    ['/admin', t.adminDash],
    ['/admin/nodes', t.adminNodes],
    ['/admin/instances', t.adminInstances],
    ['/admin/users', t.adminUsers],
    ['/admin/market', t.adminMarket],
    ['/admin/billing', t.adminBilling],
    ['/admin/themes', t.adminThemes],
  ];

  let main = '';
  if (pathname === '/admin') {
    const s = state.adminData.stats;
    const totalInst = s?.instances ? Object.values(s.instances).reduce((a, b) => a + Number(b || 0), 0) : 0;
    main = `
      <div class="au-grid-4">
        <div class="au-stat"><div class="au-stat-label">${t.adminUsers}</div><div class="au-stat-val">${s?.users ?? 0}</div></div>
        <div class="au-stat"><div class="au-stat-label">${t.adminInstances}</div><div class="au-stat-val">${totalInst}</div></div>
        <div class="au-stat"><div class="au-stat-label">${t.adminNodes}</div><div class="au-stat-val">${s?.nodes ? `${s.nodes.online}/${s.nodes.total}` : '0/0'}</div></div>
        <div class="au-stat"><div class="au-stat-label">Month Revenue</div><div class="au-stat-val">${escapeHtml(currency)}${escapeHtml(s?.revenue?.month ?? '0.00')}</div></div>
      </div>
      <div class="au-table-wrap"><table class="au-table">
        <thead><tr><th>Order</th><th>User</th><th>Amount</th><th>Status</th><th>Time</th></tr></thead>
        <tbody>${(s?.recentOrders || []).map((o) => `<tr><td>${escapeHtml(o.no)}</td><td>${escapeHtml(o.user?.username || '—')}</td><td>${escapeHtml(currency)}${escapeHtml(o.amount)}</td><td><span class="au-badge ok">${escapeHtml(o.status)}</span></td><td>${fmtDate(o.createdAt)}</td></tr>`).join('') || `<tr><td colspan="5" style="text-align:center;color:var(--au-muted)">${t.empty}</td></tr>`}</tbody>
      </table></div>
    `;
  } else if (pathname.startsWith('/admin/nodes')) {
    const rows = state.adminData.nodes || [];
    main = `<div class="au-table-wrap"><table class="au-table"><thead><tr><th>ID</th><th>Name</th><th>${t.region}</th><th>Status</th></tr></thead><tbody>${rows.map((n) => `<tr><td>#${n.id}</td><td><strong>${escapeHtml(n.name)}</strong></td><td>${escapeHtml(n.region)}</td><td><span class="au-badge ${n.status === 'ONLINE' ? 'ok' : 'danger'}">${escapeHtml(n.status)}</span></td></tr>`).join('') || `<tr><td colspan="4" style="text-align:center">${t.empty}</td></tr>`}</tbody></table></div>`;
  } else if (pathname.startsWith('/admin/instances')) {
    main = renderInstanceTable(state.adminData.instances || [], t, true);
  } else if (pathname.startsWith('/admin/users')) {
    const rows = state.adminData.users || [];
    main = `<div class="au-table-wrap"><table class="au-table"><thead><tr><th>ID</th><th>Username</th><th>Email</th><th>Role</th><th>${t.balance}</th></tr></thead><tbody>${rows.map((u) => `<tr><td>#${u.id}</td><td><strong>${escapeHtml(u.username)}</strong></td><td>${escapeHtml(u.email)}</td><td><span class="au-badge">${escapeHtml(u.role)}</span></td><td>${escapeHtml(currency)}${escapeHtml(u.balance)}</td></tr>`).join('') || `<tr><td colspan="5" style="text-align:center">${t.empty}</td></tr>`}</tbody></table></div>`;
  } else if (pathname.startsWith('/admin/market')) {
    const rows = state.adminData.market || [];
    main = `<div class="au-table-wrap"><table class="au-table"><thead><tr><th>ID</th><th>Plan</th><th>Price</th><th>Status</th><th>Action</th></tr></thead><tbody>${rows.map((m) => `<tr><td>#${m.id}</td><td>${escapeHtml(m.plan || '—')}</td><td>${escapeHtml(currency)}${escapeHtml(m.price)}</td><td><span class="au-badge">${escapeHtml(m.status)}</span></td><td>${m.status === 'ACTIVE' ? `<button type="button" class="au-btn au-btn-danger au-btn-sm" data-admin-rm-market="${m.id}">${t.takedown}</button>` : '—'}</td></tr>`).join('') || `<tr><td colspan="5" style="text-align:center">${t.empty}</td></tr>`}</tbody></table></div>`;
  } else if (pathname.startsWith('/admin/billing')) {
    const rows = state.adminData.orders || [];
    main = `<div class="au-table-wrap"><table class="au-table"><thead><tr><th>No</th><th>User</th><th>Amount</th><th>Status</th><th>Time</th></tr></thead><tbody>${rows.map((o) => `<tr><td>${escapeHtml(o.no)}</td><td>${escapeHtml(o.user?.username || '—')}</td><td>${escapeHtml(currency)}${escapeHtml(o.amount)}</td><td><span class="au-badge">${escapeHtml(o.status)}</span></td><td>${fmtDate(o.createdAt)}</td></tr>`).join('') || `<tr><td colspan="5" style="text-align:center">${t.empty}</td></tr>`}</tbody></table></div>`;
  } else {
    const td = state.adminData.themes;
    const items = td?.items || [];
    main = `
      <div class="au-section-head">
        <h2>${t.adminThemes}</h2>
        <div style="display:flex;gap:8px">
          <button type="button" class="au-btn au-btn-danger au-btn-sm" id="au-restore-default-theme">${t.useDefault}</button>
          <a class="au-btn au-btn-sm" href="/__builtin/admin/themes">${t.builtinSwitch}</a>
        </div>
      </div>
      <div class="au-grid">
        ${items.map((it) => `
          <article class="au-card">
            <div class="au-card-head">
              <strong>${escapeHtml(typeof it.name === 'string' ? it.name : (it.name?.[state.locale] || it.name?.['zh-CN'] || it.short))}</strong>
              ${it.active ? `<span class="au-badge ok">Active</span>` : ''}
            </div>
            <div style="font-size:12px;color:var(--au-muted)">${escapeHtml(it.short)} · ${(it.assignedAreas || []).join(', ') || '—'}</div>
          </article>
        `).join('')}
      </div>
    `;
  }

  return `
    <div class="au-shell">
      <aside class="au-sidebar">
        <div style="display:flex;align-items:center;justify-content:space-between;gap:8px">
          <a class="au-brand" href="/" data-spa="/">
            <img src="${escapeHtml(cfg.icon || '/logo.png')}" alt="" />
            <span>${escapeHtml(cfg.siteName || 'PaleDove')}</span>
          </a>
          <span class="au-badge warn">${escapeHtml(ts.adminBrandTag || 'ADMIN')}</span>
        </div>
        <nav class="au-side-nav">
          ${nav.map(([to, label]) => `<button type="button" class="au-side-item ${pathname === to ? 'active' : ''}" data-spa="${to}">${label}</button>`).join('')}
        </nav>
        <div class="au-side-footer">
          <a class="au-btn au-btn-sm" href="/__builtin/admin/themes">${t.builtinSwitch}</a>
          <button type="button" class="au-btn au-btn-danger au-btn-sm" id="au-logout-btn">${t.signOut}</button>
        </div>
      </aside>
      <div class="au-shell-main">
        <header class="au-topbar">
          <strong>${t.admin} · ${escapeHtml(state.me?.username || '')}</strong>
          <div class="au-links">
            <button type="button" class="au-link" data-spa="/">${t.home}</button>
            <button type="button" class="au-link" id="au-lang">${state.locale === 'en' ? '中文' : 'EN'}</button>
            <button type="button" class="au-link" id="au-theme">◐</button>
          </div>
        </header>
        <main class="au-content">${main}</main>
      </div>
    </div>
  `;
}

function renderAuthSection(pathname, t, cfg, ts) {
  const params = new URLSearchParams(window.location.search);
  const redirectParam = params.get('redirect') || params.get('next') || '';
  const preservedQs = redirectParam ? `?redirect=${encodeURIComponent(redirectParam)}` : '';
  const alertsHtml = `
    ${state.authError ? `<div class="au-alert au-alert-error">${escapeHtml(state.authError)}</div>` : ''}
    ${state.authSuccess ? `<div class="au-alert au-alert-success">${escapeHtml(state.authSuccess)}</div>` : ''}
  `;

  if (state.pendingVerifyEmail || pathname === '/verify-email') {
    return `<main class="au-auth-wrap"><div class="au-auth-card"><h1 class="au-auth-title">${t.verifyEmailTitle}</h1><p class="au-auth-sub">${state.pendingVerifyEmail ? escapeHtml(t.verifySentNotice) : ''}</p>${alertsHtml}<div class="au-form">${state.pendingVerifyEmail ? `<button type="button" class="au-btn au-btn-block" id="au-resend-btn" ${state.authBusy ? 'disabled' : ''}>${t.resendBtn}</button>` : ''}<button type="button" class="au-btn au-btn-primary au-btn-block" data-spa="/login${preservedQs}">${t.backToLogin}</button></div></div></main>`;
  }
  if (state.challenge) {
    return `<main class="au-auth-wrap"><div class="au-auth-card"><h1 class="au-auth-title">${t.totpTitle}</h1><p class="au-auth-sub">${t.totpDesc}</p>${alertsHtml}<form class="au-form" id="au-totp-form"><div class="au-field"><input class="au-input" name="code" required autocomplete="one-time-code" placeholder="${t.totpPlaceholder}" autofocus /></div><button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.verifySubmit}</button><button type="button" class="au-btn au-btn-block" id="au-cancel-totp">${t.backToLogin}</button></form></div></main>`;
  }
  if (pathname === '/forgot-password') {
    return `<main class="au-auth-wrap"><div class="au-auth-card"><h1 class="au-auth-title">${t.forgotTitle}</h1><p class="au-auth-sub">${t.forgotSub}</p>${alertsHtml}<form class="au-form" id="au-forgot-form"><div class="au-field"><label class="au-label">${t.emailLabel}</label><input class="au-input" type="email" name="email" required placeholder="${t.emailPlaceholder}" /></div><button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.sendResetBtn}</button><button type="button" class="au-btn au-btn-block" data-spa="/login${preservedQs}">${t.backToLogin}</button></form></div></main>`;
  }
  if (pathname === '/reset-password') {
    return `<main class="au-auth-wrap"><div class="au-auth-card"><h1 class="au-auth-title">${t.resetTitle}</h1><p class="au-auth-sub">${t.resetSub}</p>${alertsHtml}<form class="au-form" id="au-reset-form"><div class="au-field"><label class="au-label">${t.passwordLabel}</label><input class="au-input" type="password" name="password" minlength="8" required placeholder="${t.passwordPlaceholder}" /></div><button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.resetSubmitBtn}</button><button type="button" class="au-btn au-btn-block" data-spa="/login">${t.backToLogin}</button></form></div></main>`;
  }

  const isRegister = pathname === '/register';
  const allowRegister = cfg.allowRegister !== false;
  const oauthProviders = Array.isArray(cfg.oauth) ? cfg.oauth : [];
  const storedAff = (() => { try { return localStorage.getItem(AFF_KEY) || ''; } catch { return ''; } })();
  const oauthQs = new URLSearchParams({ ...(redirectParam ? { next: redirectParam } : {}), ...(storedAff ? { aff: storedAff } : {}) }).toString();
  const oauthHtml = oauthProviders.length
    ? `<div class="au-divider">${t.orOauth}</div><div class="au-oauth-list">${oauthProviders.map((p) => `<a class="au-oauth-btn" href="/api/auth/oauth/${encodeURIComponent(p.id)}/start${oauthQs ? `?${oauthQs}` : ''}">${escapeHtml(p.name)}</a>`).join('')}</div>`
    : '';

  return `
    <main class="au-auth-wrap">
      <div class="au-auth-card">
        ${allowRegister ? `<div class="au-tabs"><button type="button" class="au-tab ${!isRegister ? 'active' : ''}" data-spa="/login${preservedQs}">${t.signIn}</button><button type="button" class="au-tab ${isRegister ? 'active' : ''}" data-spa="/register${preservedQs}">${t.signUp}</button></div>` : ''}
        <h1 class="au-auth-title">${isRegister ? t.signUp : t.signIn}</h1>
        <p class="au-auth-sub">${escapeHtml(ts.authHeadline || cfg.siteName || 'PaleDove')}</p>
        ${alertsHtml}
        ${isRegister && !allowRegister
          ? `<div class="au-alert au-alert-error">${t.regClosed}</div>`
          : isRegister
            ? `<form class="au-form" id="au-register-form"><div class="au-field"><label class="au-label">${t.emailLabel}</label><input class="au-input" type="email" name="email" required placeholder="${t.emailPlaceholder}" /></div><div class="au-field"><label class="au-label">${t.usernameLabel}</label><input class="au-input" type="text" name="username" required placeholder="${t.usernamePlaceholder}" /></div><div class="au-field"><label class="au-label">${t.passwordLabel}</label><input class="au-input" type="password" name="password" minlength="8" required placeholder="${t.passwordPlaceholder}" /></div><div class="au-field"><label class="au-label">${t.passwordConfirmLabel}</label><input class="au-input" type="password" name="password2" minlength="8" required placeholder="${t.passwordPlaceholder}" /></div>${cfg.legalRequireAgree ? `<label class="au-checkbox"><input type="checkbox" name="agree" value="1" /><span>${t.agreePrefix} <a href="/terms" target="_blank">${t.terms}</a> &amp; <a href="/privacy" target="_blank">${t.privacy}</a></span></label>` : ''}<button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.signUp}</button></form>${oauthHtml}`
            : `<form class="au-form" id="au-login-form"><div class="au-field"><label class="au-label">${t.accountLabel}</label><input class="au-input" type="text" name="account" required placeholder="${t.accountPlaceholder}" /></div><div class="au-field"><div class="au-field-row"><label class="au-label">${t.passwordLabel}</label>${cfg.mailEnabled ? `<button type="button" class="au-text-link" data-spa="/forgot-password">${t.forgotLink}</button>` : ''}</div><input class="au-input" type="password" name="password" required placeholder="${t.passwordPlaceholder}" /></div><button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.signIn}</button></form>${oauthHtml}`}
      </div>
    </main>
  `;
}

function renderModalHtml(t, cfg) {
  const modal = state.modal;
  if (!modal) return '';
  const currency = cfg.currency || '¥';
  let body = modal.loading ? '<p style="color:var(--au-muted)">Loading…</p>' : '';
  if (!modal.loading && modal.type === 'ping') {
    const p = modal.data;
    const rows = (p?.results || []).slice(0, 24);
    body = `
      <div style="display:flex;gap:12px;flex-wrap:wrap;font-size:13px">
        <span class="au-badge ${p?.verdict === 'NORMAL' ? 'ok' : p?.verdict === 'ABNORMAL' ? 'danger' : ''}">${escapeHtml(p?.verdict ? (t[`verdict${p.verdict}`] || p.verdict) : '—')}</span>
        <span>${p?.reachable ?? 0}/${p?.total ?? 0}</span>
        <span style="color:var(--au-muted)">${fmtDate(p?.testedAt)}</span>
      </div>
      <div class="au-chips">${rows.map((r) => `<span class="au-chip">${escapeHtml(r.id)}: ${r.latency != null ? `${Math.round(r.latency)}ms` : 'Timeout'}</span>`).join('')}</div>
    `;
  } else if (!modal.loading && modal.type === 'history') {
    const pts = modal.data?.points || [];
    body = pts.length
      ? `<div class="au-table-wrap"><table class="au-table"><thead><tr><th>Date</th><th>Price</th></tr></thead><tbody>${pts.map((pt) => `<tr><td>${fmtDate(pt.at || pt.date)}</td><td>${escapeHtml(currency)}${escapeHtml(pt.price)}</td></tr>`).join('')}</tbody></table></div>`
      : `<p style="color:var(--au-muted)">${t.empty}</p>`;
  }
  return `
    <div class="au-modal-mask" id="au-modal-mask">
      <div class="au-modal">
        <div class="au-card-head">
          <h3>${escapeHtml(modal.title)}</h3>
          <button type="button" class="au-btn au-btn-sm" id="au-modal-close">${t.close}</button>
        </div>
        ${body}
      </div>
    </div>
  `;
}

function render() {
  const root = document.getElementById('aurora-app');
  if (!root || !state.config) return;
  applyThemeVisuals();

  const t = DICT[state.locale] || DICT['zh-CN'];
  const cfg = state.config;
  const ts = state.themeSettings || {};
  const pathname = window.location.pathname;
  const area = classifyArea(pathname);

  if (state.me && (pathname === '/login' || pathname === '/register')) {
    navigateTo(resolveLandingUrl(state.me));
    return;
  }

  const toastHtml = state.toast
    ? `<div style="position:fixed;right:20px;bottom:20px;z-index:80" class="au-alert ${state.toast.isError ? 'au-alert-error' : 'au-alert-success'}">${escapeHtml(state.toast.msg)}</div>`
    : '';

  if (area === 'console') {
    root.innerHTML = renderConsoleShell(pathname, t, cfg, ts) + renderModalHtml(t, cfg) + toastHtml;
    bindCommonHandlers(root, t, cfg);
    return;
  }
  if (area === 'admin') {
    root.innerHTML = renderAdminShell(pathname, t, cfg, ts) + renderModalHtml(t, cfg) + toastHtml;
    bindCommonHandlers(root, t, cfg);
    return;
  }

  const consoleUrl = state.me ? (state.me.role === 'ADMIN' ? '/admin' : '/console/dashboard') : '/login';
  const banner = typeof ts.bannerText === 'string' && ts.bannerText.trim()
    ? `<div class="au-banner">${escapeHtml(ts.bannerText)}</div>`
    : '';
  const body = area === 'auth' ? renderAuthSection(pathname, t, cfg, ts) : renderPublicBody(pathname, t, cfg, ts);

  root.innerHTML = `
    ${banner}
    <header class="au-nav">
      <div class="au-container au-nav-inner">
        <a class="au-brand" href="/" data-spa="/">
          <img src="${escapeHtml(cfg.icon || '/logo.png')}" alt="" />
          <span>${escapeHtml(cfg.siteName || 'PaleDove')}</span>
        </a>
        <div class="au-links">
          <button type="button" class="au-link ${pathname === '/' ? 'active' : ''}" data-spa="/">${t.home}</button>
          <button type="button" class="au-link ${pathname.startsWith('/store') ? 'active' : ''}" data-spa="/store">${t.store}</button>
          ${cfg.marketEnabled ? `<button type="button" class="au-link ${pathname === '/market' ? 'active' : ''}" data-spa="/market">${t.market}</button>` : ''}
          <button type="button" class="au-link ${pathname.startsWith('/help') ? 'active' : ''}" data-spa="/help">${t.help}</button>
          <button type="button" class="au-link" id="au-lang">${state.locale === 'en' ? '中文' : 'EN'}</button>
          <button type="button" class="au-link" id="au-theme">◐</button>
          ${state.me
            ? `<button type="button" class="au-btn au-btn-primary au-btn-sm" data-spa="${consoleUrl}">${state.me.role === 'ADMIN' ? t.admin : t.console}</button>`
            : `<button type="button" class="au-btn au-btn-primary au-btn-sm" data-spa="/login">${t.signIn}</button>`}
        </div>
      </div>
    </header>
    ${body}
    <footer class="au-footer">
      <div class="au-container">
        ${escapeHtml(cfg.footer || `© ${new Date().getFullYear()} ${cfg.siteName || 'PaleDove'}. Powered by PaleDove.`)}
      </div>
    </footer>
    ${renderModalHtml(t, cfg)}
    ${toastHtml}
  `;

  bindCommonHandlers(root, t, cfg);
}

function bindCommonHandlers(root, t, cfg) {
  for (const el of root.querySelectorAll('[data-spa]')) {
    el.addEventListener('click', (e) => {
      e.preventDefault();
      navigateTo(el.getAttribute('data-spa'));
    });
  }

  document.getElementById('au-lang')?.addEventListener('click', () => {
    state.locale = state.locale === 'en' ? 'zh-CN' : 'en';
    try { localStorage.setItem(LOCALE_KEY, state.locale); } catch { /* ignore */ }
    render();
  });

  document.getElementById('au-theme')?.addEventListener('click', () => {
    const isDark = document.documentElement.getAttribute('data-theme') === 'dark'
      || (!document.documentElement.getAttribute('data-theme') && window.matchMedia('(prefers-color-scheme: dark)').matches);
    applyAppearance(isDark ? 'light' : 'dark');
  });

  document.getElementById('au-logout-btn')?.addEventListener('click', async () => {
    await apiPost('/auth/logout', {}).catch(() => undefined);
    state.me = null;
    navigateTo('/login');
  });

  // 交易市场筛选
  document.getElementById('au-m-apply')?.addEventListener('click', async () => {
    state.market.q = document.getElementById('au-m-search')?.value?.trim() || '';
    state.market.region = document.getElementById('au-m-region')?.value || '';
    state.market.type = document.getElementById('au-m-type')?.value || '';
    state.market.sort = document.getElementById('au-m-sort')?.value || 'NEWEST';
    await loadMarketList();
    render();
  });

  // 拨测快照弹窗
  for (const btn of root.querySelectorAll('[data-ping-id]')) {
    btn.addEventListener('click', async () => {
      const id = btn.getAttribute('data-ping-id');
      state.modal = { type: 'ping', loading: true, data: null, title: `${t.pingTitle} · ${btn.getAttribute('data-ping-title') || ''}` };
      render();
      try {
        state.modal.data = await apiGet(`/public/market/${id}/ping`);
      } catch (err) {
        notify(err.message, true);
        state.modal = null;
      } finally {
        if (state.modal) state.modal.loading = false;
        render();
      }
    });
  }

  // 30 天成交价走势弹窗
  for (const btn of root.querySelectorAll('[data-history-id]')) {
    btn.addEventListener('click', async () => {
      const id = btn.getAttribute('data-history-id');
      state.modal = { type: 'history', loading: true, data: null, title: `${t.historyTitle} · ${btn.getAttribute('data-history-title') || ''}` };
      render();
      try {
        state.modal.data = await apiGet(`/public/market/${id}/history`);
      } catch (err) {
        notify(err.message, true);
        state.modal = null;
      } finally {
        if (state.modal) state.modal.loading = false;
        render();
      }
    });
  }

  // 购买市场商品
  for (const btn of root.querySelectorAll('[data-buy-listing]')) {
    btn.addEventListener('click', async () => {
      const id = btn.getAttribute('data-buy-listing');
      try {
        const res = await apiPost(`/market/listings/${id}/buy`, {});
        notify(`Purchased! Instance #${res.instanceId}`);
        await loadMarketList();
        render();
      } catch (err) {
        notify(err.message, true);
      }
    });
  }

  // 用户控制台实例电源操作
  for (const btn of root.querySelectorAll('[data-power]')) {
    btn.addEventListener('click', async () => {
      const [id, action] = (btn.getAttribute('data-power') || '').split(':');
      try {
        await apiPost(`/instances/${id}/actions`, { action });
        notify(`Action "${action}" submitted`);
        await loadConsoleRoute('/console/instances');
        render();
      } catch (err) {
        notify(err.message, true);
      }
    });
  }

  // 用户账单支付 / 取消
  for (const btn of root.querySelectorAll('[data-pay-invoice]')) {
    btn.addEventListener('click', async () => {
      const id = btn.getAttribute('data-pay-invoice');
      try {
        await apiPost(`/invoices/${id}/pay`, {});
        notify('Invoice paid');
        await loadConsoleRoute('/console/invoices');
        render();
      } catch (err) {
        notify(err.message, true);
      }
    });
  }
  for (const btn of root.querySelectorAll('[data-cancel-invoice]')) {
    btn.addEventListener('click', async () => {
      const id = btn.getAttribute('data-cancel-invoice');
      try {
        await apiPost(`/invoices/${id}/cancel`, {});
        notify('Invoice canceled');
        await loadConsoleRoute('/console/invoices');
        render();
      } catch (err) {
        notify(err.message, true);
      }
    });
  }

  // 管理员下架市场商品 / 一键切回内置默认主题
  for (const btn of root.querySelectorAll('[data-admin-rm-market]')) {
    btn.addEventListener('click', async () => {
      const id = btn.getAttribute('data-admin-rm-market');
      try {
        await apiPost(`/admin/market/${id}/remove`, { reason: 'Removed by admin' });
        notify('Listing removed');
        await loadAdminRoute('/admin/market');
        render();
      } catch (err) {
        notify(err.message, true);
      }
    });
  }
  document.getElementById('au-restore-default-theme')?.addEventListener('click', async () => {
    try {
      await apiMutate('PUT', '/admin/themes/active', { short: 'default', areasOverride: null });
      window.location.assign('/admin/themes');
    } catch (err) {
      notify(err.message, true);
    }
  });

  document.getElementById('au-modal-close')?.addEventListener('click', () => { state.modal = null; render(); });
  document.getElementById('au-modal-mask')?.addEventListener('click', (e) => {
    if (e.target.id === 'au-modal-mask') { state.modal = null; render(); }
  });

  if (classifyArea(window.location.pathname) === 'auth') bindAuthHandlers(root, t, cfg);
}

function bindAuthHandlers(root, t, cfg) {
  root.querySelector('#au-login-form')?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    const account = String(fd.get('account') || '').trim();
    const password = String(fd.get('password') || '');
    state.authBusy = true; state.authError = ''; render();
    try {
      const r = await apiPost('/auth/login', { account, password });
      if (r.needTotp && r.challenge) { state.challenge = r.challenge; state.authBusy = false; render(); return; }
      if (r.user) { state.me = r.user; window.location.assign(resolveLandingUrl(r.user)); }
    } catch (err) {
      state.authBusy = false;
      if (err.code === 'EMAIL_NOT_VERIFIED') state.pendingVerifyEmail = account.includes('@') ? account : '';
      else state.authError = err.message;
      render();
    }
  });

  root.querySelector('#au-totp-form')?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    state.authBusy = true; state.authError = ''; render();
    try {
      const r = await apiPost('/auth/login/2fa', { challenge: state.challenge, code: String(fd.get('code') || '').trim() });
      if (r.user) window.location.assign(resolveLandingUrl(r.user));
    } catch (err) {
      state.authBusy = false; state.authError = err.message; render();
    }
  });

  root.querySelector('#au-cancel-totp')?.addEventListener('click', () => { state.challenge = ''; state.authError = ''; render(); });

  root.querySelector('#au-register-form')?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    const email = String(fd.get('email') || '').trim();
    const username = String(fd.get('username') || '').trim();
    const password = String(fd.get('password') || '');
    const password2 = String(fd.get('password2') || '');
    const agreeTerms = fd.get('agree') === '1';
    if (password !== password2) { state.authError = t.passwordMismatch; render(); return; }
    if (cfg.legalRequireAgree && !agreeTerms) { state.authError = t.agreeRequired; render(); return; }
    let aff;
    try { aff = localStorage.getItem(AFF_KEY) || undefined; } catch { aff = undefined; }
    state.authBusy = true; state.authError = ''; render();
    try {
      const r = await apiPost('/auth/register', { email, username, password, agreeTerms, aff });
      state.authBusy = false;
      if (r.needVerify) { state.pendingVerifyEmail = email; render(); return; }
      if (r.user) window.location.assign(resolveLandingUrl(r.user));
    } catch (err) {
      state.authBusy = false; state.authError = err.message; render();
    }
  });

  root.querySelector('#au-resend-btn')?.addEventListener('click', async () => {
    if (!state.pendingVerifyEmail) return;
    state.authBusy = true; state.authError = ''; render();
    try {
      await apiPost('/auth/resend-verification', { email: state.pendingVerifyEmail });
      state.authSuccess = t.resentDone;
    } catch (err) { state.authError = err.message; }
    finally { state.authBusy = false; render(); }
  });

  root.querySelector('#au-forgot-form')?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    state.authBusy = true; state.authError = ''; render();
    try {
      await apiPost('/auth/forgot-password', { email: String(fd.get('email') || '').trim() });
      state.authSuccess = t.resetSent;
    } catch (err) { state.authError = err.message; }
    finally { state.authBusy = false; render(); }
  });

  root.querySelector('#au-reset-form')?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    const token = new URLSearchParams(window.location.search).get('token') || '';
    state.authBusy = true; state.authError = ''; render();
    try {
      await apiPost('/auth/reset-password', { token, password: String(fd.get('password') || '') });
      state.authSuccess = t.resetSuccess;
    } catch (err) { state.authError = err.message; }
    finally { state.authBusy = false; render(); }
  });
}

async function bootstrap() {
  const [cfgRes, themeRes, prodRes, planRes, imgRes, meRes] = await Promise.all([
    fetch('/api/public/config').then((r) => r.json()),
    fetch(`/api/public/theme?short=${encodeURIComponent(THEME_SHORT)}`).then((r) => (r.ok ? r.json() : null)),
    fetch('/api/public/products').then((r) => (r.ok ? r.json() : [])),
    fetch('/api/public/plans').then((r) => (r.ok ? r.json() : [])),
    fetch('/api/public/images').then((r) => (r.ok ? r.json() : [])),
    fetch('/api/auth/me').then((r) => (r.ok ? r.json() : { user: null })),
  ]);
  state.config = cfgRes;
  state.themeSettings = themeRes?.settings || cfgRes?.themeSettings || {};
  state.products = Array.isArray(prodRes) ? prodRes : [];
  state.plans = Array.isArray(planRes) ? planRes : [];
  state.images = Array.isArray(imgRes) ? imgRes : [];
  state.me = meRes?.user ?? null;
  if (document.documentElement.dataset.pdPreview) {
    const area = classifyArea(window.location.pathname);
    if (area === 'auth') state.me = null;
    if (area === 'console' && state.me) state.me = { ...state.me, role: 'USER' };
  }
  await onRouteEnter();
}

bootstrap().catch((err) => {
  console.error('Aurora theme failed to load:', err);
});
