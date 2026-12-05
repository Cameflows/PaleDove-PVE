// 账单生成与支付跳转过渡状态机：跨页面切换与外壳变更保持连贯的视觉交接，避免点击下单或支付后突兀硬切。
import { useSyncExternalStore } from 'react';
import type { InvoiceDTO, InvoiceType } from '../shared/index';

export type InvoiceTransitionMode = 'create' | 'pay';
export type InvoiceTransitionPhase = 'idle' | 'creating' | 'ready' | 'navigating' | 'exiting';

export interface InvoiceTransitionState {
  /** 单调递增序号，隔离已取消或过期的异步回调 */
  runId: number;
  /** 过渡场景：create 为生成账单跳结算页，pay 为结算账单跳实例页 */
  mode: InvoiceTransitionMode;
  phase: InvoiceTransitionPhase;
  kind: InvoiceType;
  /** 操作对象摘要（如产品 / 套餐、主机名或账单号），提交瞬间即可呈现 */
  subject: string | null;
  /** 发起过渡时的页面路径，用于监测用户在跳转前主动离开 */
  originPath: string | null;
  /** 关联的账单快照（支付场景提交时即可携带，生成场景在接口成功后写入） */
  invoice: InvoiceDTO | null;
  /** 目标页面路由 */
  targetPath: string | null;
  /** 刚完成遮罩交接的账单 ID，驱动账单详情页的分层入场（仅内存有效，刷新不重播） */
  revealedInvoiceId: number | null;
  /** 刚完成遮罩交接的目标路径，驱动支付成功后目标页的柔和入场 */
  revealedPath: string | null;
  revealedMode: InvoiceTransitionMode | null;
  revealedRunId: number;
}

const INITIAL: InvoiceTransitionState = {
  runId: 0,
  mode: 'create',
  phase: 'idle',
  kind: 'PURCHASE',
  subject: null,
  originPath: null,
  invoice: null,
  targetPath: null,
  revealedInvoiceId: null,
  revealedPath: null,
  revealedMode: null,
  revealedRunId: 0,
};

let state: InvoiceTransitionState = INITIAL;
let seq = 0;
let startedAt = 0;
let dwellTimer: number | undefined;
let exitTimer: number | undefined;
let watchdogTimer: number | undefined;
let revealResetTimer: number | undefined;

const subs = new Set<() => void>();
const emit = () => subs.forEach((fn) => fn());

const clearTimers = () => {
  window.clearTimeout(dwellTimer);
  window.clearTimeout(exitTimer);
  window.clearTimeout(watchdogTimer);
  dwellTimer = undefined;
  exitTimer = undefined;
  watchdogTimer = undefined;
};

const reducedMotion = () =>
  typeof window !== 'undefined' && typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches;

/** 「处理中」最短停留时间：接口响应很快时避免一闪而过 */
export const invoiceCreateMinMs = () => (reducedMotion() ? 140 : 480);
/** 「已完成」确认停留时间：让用户清晰看到结果与金额后再切页 */
export const invoiceReadyHoldMs = (mode: InvoiceTransitionMode = 'create') =>
  reducedMotion() ? 220 : mode === 'pay' ? 780 : 720;
/** 遮罩退场动画时长 */
export const invoiceExitMs = () => (reducedMotion() ? 60 : 320);

function setState(next: InvoiceTransitionState) {
  state = next;
  emit();
}

/** 提交下单 / 续费 / 流量重置 / 支付账单时启动过渡遮罩，返回本次流程 runId */
export function startInvoiceTransition(options: {
  mode?: InvoiceTransitionMode;
  kind: InvoiceType;
  subject?: string | null;
  invoice?: InvoiceDTO | null;
  originPath: string;
}): number {
  clearTimers();
  window.clearTimeout(revealResetTimer);
  revealResetTimer = undefined;
  const runId = ++seq;
  startedAt = performance.now();
  setState({
    runId,
    mode: options.mode ?? 'create',
    phase: 'creating',
    kind: options.kind,
    subject: options.subject?.trim() || null,
    originPath: options.originPath,
    invoice: options.invoice ?? null,
    targetPath: null,
    revealedInvoiceId: null,
    revealedPath: null,
    revealedMode: null,
    revealedRunId: 0,
  });
  // 安全兜底：异常挂起时不永久锁死界面
  watchdogTimer = window.setTimeout(() => {
    if (state.runId === runId && state.phase === 'creating') cancelInvoiceTransition(runId);
  }, 25_000);
  return runId;
}

/** 接口成功后进入「已完成」确认阶段，保证最短停留并等待目标页代码块预加载完毕 */
export async function completeInvoiceCreation(
  runId: number,
  invoice: InvoiceDTO,
  targetPath: string,
  preloadPromise?: Promise<unknown>,
) {
  const elapsed = performance.now() - startedAt;
  const remain = Math.max(0, invoiceCreateMinMs() - elapsed);
  const waitDwell =
    remain > 0
      ? new Promise<void>((resolve) => {
          dwellTimer = window.setTimeout(resolve, remain);
        })
      : Promise.resolve();
  await Promise.all([waitDwell, preloadPromise?.catch(() => undefined)]);
  if (state.runId !== runId || state.phase !== 'creating') return;
  window.clearTimeout(watchdogTimer);
  setState({
    ...state,
    phase: 'ready',
    invoice,
    targetPath,
  });
}

/** 进入路由切换阶段：遮罩保持覆盖，待目标页渲染就绪后再平滑退场 */
export function beginInvoiceNavigation(runId: number) {
  if (state.runId !== runId || state.phase !== 'ready') return;
  window.clearTimeout(watchdogTimer);
  setState({ ...state, phase: 'navigating' });
  // 若目标路径因重定向或权限原因未命中，确保遮罩最多 2.5 秒后自动退场
  watchdogTimer = window.setTimeout(() => {
    if (state.runId === runId && state.phase === 'navigating') beginInvoiceExit(runId);
  }, 2500);
}

/** 目标页已在遮罩下方就绪，同步淡出遮罩并触发目标页柔和入场 */
export function beginInvoiceExit(runId: number) {
  if (state.runId !== runId || (state.phase !== 'navigating' && state.phase !== 'ready')) return;
  window.clearTimeout(watchdogTimer);
  const revealedId = state.mode === 'create' ? (state.invoice?.id ?? null) : null;
  const revealedPath = state.targetPath;
  const revealedMode = state.mode;
  setState({
    ...state,
    phase: 'exiting',
    revealedInvoiceId: revealedId,
    revealedPath,
    revealedMode,
    revealedRunId: runId,
  });
  exitTimer = window.setTimeout(() => {
    if (state.runId !== runId) return;
    setState({
      ...INITIAL,
      runId,
      revealedInvoiceId: revealedId,
      revealedPath,
      revealedMode,
      revealedRunId: runId,
    });
    revealResetTimer = window.setTimeout(() => {
      if (state.revealedRunId === runId) {
        setState({ ...state, revealedInvoiceId: null, revealedPath: null, revealedMode: null, revealedRunId: 0 });
      }
    }, 1200);
  }, invoiceExitMs());
}

/** 接口失败或用户在跳转前主动离开时快速收起遮罩 */
export function cancelInvoiceTransition(runId?: number) {
  if (runId !== undefined && state.runId !== runId) return;
  clearTimers();
  if (state.phase === 'idle') return;
  const activeRun = state.runId;
  setState({ ...state, phase: 'exiting', revealedInvoiceId: null, revealedPath: null, revealedMode: null, revealedRunId: 0 });
  exitTimer = window.setTimeout(() => {
    if (state.runId === activeRun) setState({ ...INITIAL, runId: activeRun });
  }, reducedMotion() ? 40 : 180);
}

export function getInvoiceTransitionState(): InvoiceTransitionState {
  return state;
}

/** 当前路由是否正在由账单过渡遮罩接管入场（供 PageTransition 协同，避免生硬双跳） */
export function isInvoiceTransitionHandling(pathname: string): boolean {
  if (state.targetPath === pathname && (state.phase === 'navigating' || state.phase === 'exiting')) return true;
  if (state.revealedPath === pathname && state.revealedRunId > 0) return true;
  if (state.revealedInvoiceId && pathname === `/console/invoices/${state.revealedInvoiceId}`) return true;
  return false;
}

export function useInvoiceTransition(): InvoiceTransitionState {
  return useSyncExternalStore(
    (cb) => {
      subs.add(cb);
      return () => subs.delete(cb);
    },
    () => state,
  );
}
