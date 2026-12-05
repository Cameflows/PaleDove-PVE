const THEME_KEY = 'paledove-theme';
const LOCALE_KEY = 'paledove-locale';
const AFF_KEY = 'paledove-aff';

const DICT = {
  'zh-CN': {
    home: '首页',
    store: '全部套餐',
    console: '进入控制台',
    signIn: '登录',
    signUp: '注册',
    explore: '选购云服务器',
    featured: '精选云服务器',
    allPlans: '全部在售套餐',
    inStock: '现货在售',
    soldOut: '暂时售罄',
    perMonth: '/ 月起',
    orderNow: '立即开通',
    cpu: '处理器',
    mem: '内存',
    disk: '存储空间',
    bw: '峰值带宽',
    empty: '暂无可售套餐',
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
    store: 'All Plans',
    console: 'Console',
    signIn: 'Sign In',
    signUp: 'Sign Up',
    explore: 'Browse Cloud Servers',
    featured: 'Featured Cloud Plans',
    allPlans: 'All Available Plans',
    inStock: 'In Stock',
    soldOut: 'Sold Out',
    perMonth: '/ mo',
    orderNow: 'Deploy',
    cpu: 'vCPU',
    mem: 'Memory',
    disk: 'Storage',
    bw: 'Bandwidth',
    empty: 'No plans available right now',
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
    totpDesc: 'Enter the 6-digit authenticator code or a recovery code',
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
    verifySentNotice: 'Account created! Please check your inbox and verify your email before signing in.',
    resendBtn: 'Resend Verification Email',
    resentDone: 'Verification email resent.',
    verifying: 'Verifying your email…',
    verifyOk: 'Email verified! You can now sign in.',
  },
};

const state = {
  config: null,
  products: [],
  plans: [],
  me: null,
  locale: localStorage.getItem(LOCALE_KEY) === 'en' ? 'en' : 'zh-CN',
  authError: '',
  authSuccess: '',
  authBusy: false,
  challenge: '',
  pendingVerifyEmail: '',
};

// 记录推广码参数 ?aff=xxx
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

async function apiPost(path, body) {
  const res = await fetch(`/api${path}`, {
    method: 'POST',
    credentials: 'same-origin',
    headers: {
      'content-type': 'application/json',
      'x-requested-with': 'XMLHttpRequest',
      'x-locale': state.locale,
    },
    body: JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error(data.message || `Request failed (${res.status})`);
    err.code = data.error;
    throw err;
  }
  return data;
}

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

function navigateTo(path) {
  state.authError = '';
  state.authSuccess = '';
  state.challenge = '';
  state.pendingVerifyEmail = '';
  if (window.location.pathname + window.location.search !== path) {
    window.history.pushState({}, '', path);
  }
  if (window.location.pathname === '/verify-email') {
    void triggerTokenEmailVerify();
  }
  render();
}

window.addEventListener('popstate', () => {
  state.authError = '';
  state.authSuccess = '';
  render();
});

async function triggerTokenEmailVerify() {
  const token = new URLSearchParams(window.location.search).get('token');
  if (!token) return;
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

function renderAuthSection(pathname, t, cfg, ts) {
  const search = window.location.search;
  const params = new URLSearchParams(search);
  const redirectParam = params.get('redirect') || params.get('next') || '';
  const preservedQs = redirectParam ? `?redirect=${encodeURIComponent(redirectParam)}` : '';

  const alertsHtml = `
    ${state.authError ? `<div class="au-alert au-alert-error">${escapeHtml(state.authError)}</div>` : ''}
    ${state.authSuccess ? `<div class="au-alert au-alert-success">${escapeHtml(state.authSuccess)}</div>` : ''}
  `;

  // 邮箱待验证提示视图
  if (state.pendingVerifyEmail || pathname === '/verify-email') {
    return `
      <main class="au-auth-wrap">
        <div class="au-auth-card">
          <h1 class="au-auth-title">${t.verifyEmailTitle}</h1>
          <p class="au-auth-sub">${state.pendingVerifyEmail ? escapeHtml(t.verifySentNotice) : ''}</p>
          ${alertsHtml}
          <div class="au-form">
            ${
              state.pendingVerifyEmail
                ? `<button type="button" class="au-btn au-btn-block" id="au-resend-btn" ${state.authBusy ? 'disabled' : ''}>${t.resendBtn}</button>`
                : ''
            }
            <button type="button" class="au-btn au-btn-primary au-btn-block" data-spa="/login${preservedQs}">${t.backToLogin}</button>
          </div>
        </div>
      </main>
    `;
  }

  // 两步验证视图
  if (state.challenge) {
    return `
      <main class="au-auth-wrap">
        <div class="au-auth-card">
          <h1 class="au-auth-title">${t.totpTitle}</h1>
          <p class="au-auth-sub">${t.totpDesc}</p>
          ${alertsHtml}
          <form class="au-form" id="au-totp-form">
            <div class="au-field">
              <input class="au-input" name="code" required autocomplete="one-time-code" placeholder="${t.totpPlaceholder}" autofocus />
            </div>
            <button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.verifySubmit}</button>
            <button type="button" class="au-btn au-btn-block" id="au-cancel-totp">${t.backToLogin}</button>
          </form>
        </div>
      </main>
    `;
  }

  // 找回密码视图
  if (pathname === '/forgot-password') {
    return `
      <main class="au-auth-wrap">
        <div class="au-auth-card">
          <h1 class="au-auth-title">${t.forgotTitle}</h1>
          <p class="au-auth-sub">${t.forgotSub}</p>
          ${alertsHtml}
          <form class="au-form" id="au-forgot-form">
            <div class="au-field">
              <label class="au-label">${t.emailLabel}</label>
              <input class="au-input" type="email" name="email" required placeholder="${t.emailPlaceholder}" />
            </div>
            <button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.sendResetBtn}</button>
            <button type="button" class="au-btn au-btn-block" data-spa="/login${preservedQs}">${t.backToLogin}</button>
          </form>
        </div>
      </main>
    `;
  }

  // 重置新密码视图
  if (pathname === '/reset-password') {
    return `
      <main class="au-auth-wrap">
        <div class="au-auth-card">
          <h1 class="au-auth-title">${t.resetTitle}</h1>
          <p class="au-auth-sub">${t.resetSub}</p>
          ${alertsHtml}
          <form class="au-form" id="au-reset-form">
            <div class="au-field">
              <label class="au-label">${t.passwordLabel}</label>
              <input class="au-input" type="password" name="password" minlength="8" required placeholder="${t.passwordPlaceholder}" />
            </div>
            <button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.resetSubmitBtn}</button>
            <button type="button" class="au-btn au-btn-block" data-spa="/login">${t.backToLogin}</button>
          </form>
        </div>
      </main>
    `;
  }

  // 登录 / 注册主卡片
  const isRegister = pathname === '/register';
  const allowRegister = cfg.allowRegister !== false;
  const oauthProviders = Array.isArray(cfg.oauth) ? cfg.oauth : [];
  const storedAff = (() => { try { return localStorage.getItem(AFF_KEY) || ''; } catch { return ''; } })();
  const oauthQs = new URLSearchParams({
    ...(redirectParam ? { next: redirectParam } : {}),
    ...(storedAff ? { aff: storedAff } : {}),
  }).toString();

  const oauthHtml = oauthProviders.length
    ? `
      <div class="au-divider">${t.orOauth}</div>
      <div class="au-oauth-list">
        ${oauthProviders
          .map(
            (p) => `
            <a class="au-oauth-btn" href="/api/auth/oauth/${encodeURIComponent(p.id)}/start${oauthQs ? `?${oauthQs}` : ''}">
              <span>${escapeHtml(p.name)}</span>
            </a>
          `,
          )
          .join('')}
      </div>
    `
    : '';

  return `
    <main class="au-auth-wrap">
      <div class="au-auth-card">
        ${
          allowRegister
            ? `
          <div class="au-tabs">
            <button type="button" class="au-tab ${!isRegister ? 'active' : ''}" data-spa="/login${preservedQs}">${t.signIn}</button>
            <button type="button" class="au-tab ${isRegister ? 'active' : ''}" data-spa="/register${preservedQs}">${t.signUp}</button>
          </div>
        `
            : ''
        }
        <h1 class="au-auth-title">${isRegister ? t.signUp : t.signIn}</h1>
        <p class="au-auth-sub">${escapeHtml(ts.authHeadline || cfg.siteName || 'PaleDove')}</p>
        ${alertsHtml}

        ${
          isRegister && !allowRegister
            ? `<div class="au-alert au-alert-error">${t.regClosed}</div>`
            : isRegister
              ? `
              <form class="au-form" id="au-register-form">
                <div class="au-field">
                  <label class="au-label">${t.emailLabel}</label>
                  <input class="au-input" type="email" name="email" required autocomplete="email" placeholder="${t.emailPlaceholder}" />
                </div>
                <div class="au-field">
                  <label class="au-label">${t.usernameLabel}</label>
                  <input class="au-input" type="text" name="username" required autocomplete="username" placeholder="${t.usernamePlaceholder}" />
                </div>
                <div class="au-field">
                  <label class="au-label">${t.passwordLabel}</label>
                  <input class="au-input" type="password" name="password" minlength="8" required autocomplete="new-password" placeholder="${t.passwordPlaceholder}" />
                </div>
                <div class="au-field">
                  <label class="au-label">${t.passwordConfirmLabel}</label>
                  <input class="au-input" type="password" name="password2" minlength="8" required autocomplete="new-password" placeholder="${t.passwordPlaceholder}" />
                </div>
                ${
                  cfg.legalRequireAgree
                    ? `
                  <label class="au-checkbox">
                    <input type="checkbox" name="agree" value="1" />
                    <span>${t.agreePrefix} <a href="/terms" target="_blank">${t.terms}</a> &amp; <a href="/privacy" target="_blank">${t.privacy}</a></span>
                  </label>
                `
                    : ''
                }
                <button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.signUp}</button>
              </form>
              ${oauthHtml}
            `
              : `
              <form class="au-form" id="au-login-form">
                <div class="au-field">
                  <label class="au-label">${t.accountLabel}</label>
                  <input class="au-input" type="text" name="account" required autocomplete="username" placeholder="${t.accountPlaceholder}" />
                </div>
                <div class="au-field">
                  <div class="au-field-row">
                    <label class="au-label">${t.passwordLabel}</label>
                    ${cfg.mailEnabled ? `<button type="button" class="au-text-link" data-spa="/forgot-password">${t.forgotLink}</button>` : ''}
                  </div>
                  <input class="au-input" type="password" name="password" required autocomplete="current-password" placeholder="${t.passwordPlaceholder}" />
                </div>
                <button type="submit" class="au-btn au-btn-primary au-btn-block" ${state.authBusy ? 'disabled' : ''}>${t.signIn}</button>
              </form>
              ${oauthHtml}
            `
        }
      </div>
    </main>
  `;
}

function bindAuthHandlers(root, t, cfg) {
  const loginForm = root.querySelector('#au-login-form');
  loginForm?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(loginForm);
    const account = String(fd.get('account') || '').trim();
    const password = String(fd.get('password') || '');
    state.authBusy = true;
    state.authError = '';
    render();
    try {
      const r = await apiPost('/auth/login', { account, password });
      if (r.needTotp && r.challenge) {
        state.challenge = r.challenge;
        state.authBusy = false;
        render();
        return;
      }
      if (r.user) window.location.assign(resolveLandingUrl(r.user));
    } catch (err) {
      state.authBusy = false;
      if (err.code === 'EMAIL_NOT_VERIFIED') {
        state.pendingVerifyEmail = account.includes('@') ? account : '';
      } else {
        state.authError = err.message;
      }
      render();
    }
  });

  const totpForm = root.querySelector('#au-totp-form');
  totpForm?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(totpForm);
    const code = String(fd.get('code') || '').trim();
    state.authBusy = true;
    state.authError = '';
    render();
    try {
      const r = await apiPost('/auth/login/2fa', { challenge: state.challenge, code });
      if (r.user) window.location.assign(resolveLandingUrl(r.user));
    } catch (err) {
      state.authBusy = false;
      state.authError = err.message;
      render();
    }
  });

  root.querySelector('#au-cancel-totp')?.addEventListener('click', () => {
    state.challenge = '';
    state.authError = '';
    render();
  });

  const regForm = root.querySelector('#au-register-form');
  regForm?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(regForm);
    const email = String(fd.get('email') || '').trim();
    const username = String(fd.get('username') || '').trim();
    const password = String(fd.get('password') || '');
    const password2 = String(fd.get('password2') || '');
    const agreeTerms = fd.get('agree') === '1';

    if (password !== password2) {
      state.authError = t.passwordMismatch;
      render();
      return;
    }
    if (cfg.legalRequireAgree && !agreeTerms) {
      state.authError = t.agreeRequired;
      render();
      return;
    }

    let aff;
    try { aff = localStorage.getItem(AFF_KEY) || undefined; } catch { aff = undefined; }

    state.authBusy = true;
    state.authError = '';
    render();
    try {
      const r = await apiPost('/auth/register', { email, username, password, agreeTerms, aff });
      state.authBusy = false;
      if (r.needVerify) {
        state.pendingVerifyEmail = email;
        render();
        return;
      }
      if (r.user) window.location.assign(resolveLandingUrl(r.user));
    } catch (err) {
      state.authBusy = false;
      state.authError = err.message;
      render();
    }
  });

  root.querySelector('#au-resend-btn')?.addEventListener('click', async () => {
    if (!state.pendingVerifyEmail) return;
    state.authBusy = true;
    state.authError = '';
    render();
    try {
      await apiPost('/auth/resend-verification', { email: state.pendingVerifyEmail });
      state.authSuccess = t.resentDone;
    } catch (err) {
      state.authError = err.message;
    } finally {
      state.authBusy = false;
      render();
    }
  });

  const forgotForm = root.querySelector('#au-forgot-form');
  forgotForm?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(forgotForm);
    const email = String(fd.get('email') || '').trim();
    state.authBusy = true;
    state.authError = '';
    render();
    try {
      await apiPost('/auth/forgot-password', { email });
      state.authSuccess = t.resetSent;
    } catch (err) {
      state.authError = err.message;
    } finally {
      state.authBusy = false;
      render();
    }
  });

  const resetForm = root.querySelector('#au-reset-form');
  resetForm?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(resetForm);
    const password = String(fd.get('password') || '');
    const token = new URLSearchParams(window.location.search).get('token') || '';
    state.authBusy = true;
    state.authError = '';
    render();
    try {
      await apiPost('/auth/reset-password', { token, password });
      state.authSuccess = t.resetSuccess;
    } catch (err) {
      state.authError = err.message;
    } finally {
      state.authBusy = false;
      render();
    }
  });
}

function render() {
  const root = document.getElementById('aurora-app');
  if (!root || !state.config) return;

  const t = DICT[state.locale] || DICT['zh-CN'];
  const cfg = state.config;
  const ts = cfg.themeSettings || {};
  const pathname = window.location.pathname;

  const authRoutes = ['/login', '/register', '/forgot-password', '/reset-password', '/verify-email'];
  const isAuthPage = authRoutes.includes(pathname);

  // 已登录用户访问登录或注册页时自动跳往对应控制台
  if (state.me && (pathname === '/login' || pathname === '/register')) {
    window.location.replace(resolveLandingUrl(state.me));
    return;
  }

  if (typeof ts.accentColor === 'string' && /^#[0-9a-fA-F]{6}$/.test(ts.accentColor)) {
    document.documentElement.style.setProperty('--au-accent', ts.accentColor);
  }
  const cols = ['2', '3', '4'].includes(String(ts.cardColumns)) ? String(ts.cardColumns) : '3';
  document.documentElement.style.setProperty('--au-cols', cols);

  const isStoreRoute = pathname.startsWith('/store');
  const consoleUrl = state.me ? (state.me.role === 'ADMIN' ? '/admin' : '/console/dashboard') : '/login';
  const banner = typeof ts.bannerText === 'string' && ts.bannerText.trim()
    ? `<div class="au-banner">${escapeHtml(ts.bannerText)}</div>`
    : '';

  let bodyContent = '';
  if (isAuthPage) {
    bodyContent = renderAuthSection(pathname, t, cfg, ts);
  } else {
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

    const currency = cfg.currency || '¥';
    const cardsHtml = visiblePlans.length
      ? visiblePlans
          .map((plan) => {
            const prod = productMap.get(plan.productId);
            const soldOut = plan.stockLeft === 0;
            const price = lowestMonthlyPrice(plan).toFixed(2);
            const memText = plan.memory >= 1024 ? `${(plan.memory / 1024).toFixed(plan.memory % 1024 ? 1 : 0)} GiB` : `${plan.memory} MiB`;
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
                  <li>${t.cpu}: ${plan.cpu} Core</li>
                  <li>${t.mem}: ${memText}</li>
                  <li>${t.disk}: ${plan.disk} GiB</li>
                  <li>${t.bw}: ${plan.bandwidthOut} Mbps</li>
                </ul>
                <div class="au-price">
                  <div>
                    <strong>${escapeHtml(currency)}${price}</strong>
                    <span style="font-size:12px;color:var(--au-muted)">${t.perMonth}</span>
                  </div>
                  <a class="au-btn au-btn-primary" href="${buyTarget}">${t.orderNow}</a>
                </div>
              </article>
            `;
          })
          .join('')
      : `<p style="color:var(--au-muted);padding:32px 0;text-align:center">${t.empty}</p>`;

    bodyContent = `
      ${
        !isStoreRoute
          ? `
        <section class="au-hero au-container">
          <h1>${escapeHtml(ts.heroHeadline || cfg.siteName || 'PaleDove')}</h1>
          <p>${escapeHtml(ts.heroSubtitle || cfg.customDescription || '')}</p>
          <div class="au-hero-actions">
            <button type="button" class="au-btn au-btn-primary" data-spa="/store">${t.explore}</button>
            ${
              state.me
                ? `<a class="au-btn" href="${consoleUrl}">${t.console}</a>`
                : `<button type="button" class="au-btn" data-spa="/register">${t.signUp}</button>`
            }
          </div>
        </section>
      `
          : ''
      }

      <main class="au-section au-container">
        <div class="au-section-head">
          <h2>${isStoreRoute ? t.allPlans : t.featured}</h2>
        </div>
        <div class="${visiblePlans.length ? 'au-grid' : ''}">
          ${cardsHtml}
        </div>
      </main>
    `;
  }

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
          <button type="button" class="au-link ${isStoreRoute ? 'active' : ''}" data-spa="/store">${t.store}</button>
          <button type="button" class="au-link" id="au-lang">${state.locale === 'en' ? '中文' : 'EN'}</button>
          <button type="button" class="au-link" id="au-theme">◐</button>
          ${
            state.me
              ? `<a class="au-btn au-btn-primary" href="${consoleUrl}">${t.console}</a>`
              : `<button type="button" class="au-btn au-btn-primary" data-spa="/login">${t.signIn}</button>`
          }
        </div>
      </div>
    </header>

    ${bodyContent}

    <footer class="au-footer">
      <div class="au-container">
        ${escapeHtml(cfg.footer || `© ${new Date().getFullYear()} ${cfg.siteName || 'PaleDove'}. Powered by PaleDove.`)}
      </div>
    </footer>
  `;

  for (const btn of root.querySelectorAll('[data-spa]')) {
    btn.addEventListener('click', (e) => {
      e.preventDefault();
      navigateTo(btn.getAttribute('data-spa'));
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

  if (isAuthPage) bindAuthHandlers(root, t, cfg);
}

async function bootstrap() {
  const [cfgRes, prodRes, planRes, meRes] = await Promise.all([
    fetch('/api/public/config').then((r) => r.json()),
    fetch('/api/public/products').then((r) => (r.ok ? r.json() : [])),
    fetch('/api/public/plans').then((r) => (r.ok ? r.json() : [])),
    fetch('/api/auth/me').then((r) => (r.ok ? r.json() : { user: null })),
  ]);
  state.config = cfgRes;
  state.products = Array.isArray(prodRes) ? prodRes : [];
  state.plans = Array.isArray(planRes) ? planRes : [];
  state.me = meRes?.user ?? null;

  if (window.location.pathname === '/verify-email') {
    await triggerTokenEmailVerify();
  } else {
    render();
  }
}

bootstrap().catch((err) => {
  console.error('Aurora theme failed to load:', err);
});
