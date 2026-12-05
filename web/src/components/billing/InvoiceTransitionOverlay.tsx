import { ArrowRight, CreditCard, ReceiptText } from 'lucide-react';
import { startTransition, useEffect, useRef, useState, type CSSProperties } from 'react';
import { useLocation, useNavigate } from 'react-router';
import { invoiceTypeLabel } from '@/components/billing/InvoiceView';
import { useI18n } from '@/i18n';
import { cn } from '@/lib/cn';
import { formatMoney } from '@/lib/format';
import {
  beginInvoiceExit,
  beginInvoiceNavigation,
  cancelInvoiceTransition,
  invoiceReadyHoldMs,
  useInvoiceTransition,
} from '@/lib/invoice-transition';
import { useCurrency } from '@/lib/queries';

/**
 * 全局账单生成与支付过渡层（挂载在 App 根部）：
 * - 同时服务「生成账单 → 账单详情」与「支付账单 → 实例详情」两段关键消费跳转；
 * - 跨越公开购买页（PublicLayout）→ 控制台页（AppShell）外壳切换，彻底消除页面硬切与跳动；
 * - 按「处理中 → 结果预览（单号 / 金额）→ 平滑淡出揭示目标页」三段节奏反馈。
 */
export function InvoiceTransitionOverlay() {
  const { t, L } = useI18n();
  const currency = useCurrency();
  const location = useLocation();
  const navigate = useNavigate();
  const state = useInvoiceTransition();
  const barRef = useRef<HTMLDivElement>(null);
  const [progressStart, setProgressStart] = useState('scaleX(0.55)');

  const active = state.phase !== 'idle';
  const isPay = state.mode === 'pay';
  const showSuccess =
    !!state.invoice &&
    !!state.targetPath &&
    (state.phase === 'ready' || state.phase === 'navigating' || state.phase === 'exiting');
  const exiting = state.phase === 'exiting';

  // 进入 ready 阶段时读取进度条当前变换矩阵，无缝推进到 100%
  useEffect(() => {
    if (state.phase === 'ready') {
      const current = barRef.current ? getComputedStyle(barRef.current).transform : 'scaleX(0.55)';
      setProgressStart(current && current !== 'none' ? current : 'scaleX(0.55)');
    } else if (state.phase === 'creating') {
      setProgressStart('scaleX(0.06)');
    }
  }, [state.phase, state.runId]);

  // 用户在尚未进入跳转前主动后退或离开来源页时，自动取消本次过渡
  useEffect(() => {
    if ((state.phase === 'creating' || state.phase === 'ready') && state.originPath && location.pathname !== state.originPath) {
      cancelInvoiceTransition(state.runId);
    }
  }, [location.pathname, state.originPath, state.phase, state.runId]);

  const jumpNow = () => {
    if (state.phase !== 'ready' || !state.targetPath) return;
    const { runId, targetPath } = state;
    beginInvoiceNavigation(runId);
    startTransition(() => {
      navigate(targetPath);
    });
  };

  // 「已完成」确认节拍结束后自动切换至目标页
  useEffect(() => {
    if (state.phase !== 'ready' || !state.targetPath) return;
    const { runId, targetPath, mode } = state;
    const timer = window.setTimeout(() => {
      beginInvoiceNavigation(runId);
      startTransition(() => {
        navigate(targetPath);
      });
    }, invoiceReadyHoldMs(mode));
    return () => window.clearTimeout(timer);
  }, [navigate, state.mode, state.phase, state.runId, state.targetPath]);

  // 监测目标页已渲染并完成两帧绘制后，同步启动遮罩退场与页面入场
  useEffect(() => {
    if (state.phase !== 'navigating' || !state.targetPath) return;
    if (location.pathname !== state.targetPath) return;
    const { runId } = state;
    let raf1 = 0;
    let raf2 = 0;
    raf1 = window.requestAnimationFrame(() => {
      raf2 = window.requestAnimationFrame(() => {
        beginInvoiceExit(runId);
      });
    });
    return () => {
      window.cancelAnimationFrame(raf1);
      window.cancelAnimationFrame(raf2);
    };
  }, [location.pathname, state.phase, state.runId, state.targetPath]);

  if (!active) return null;

  const invoice = state.invoice;
  const config = invoice?.type === 'PURCHASE' ? invoice.purchaseConfig : null;
  const summaryLine = (() => {
    if (!invoice) return state.subject;
    const target = config
      ? `${config.product} · ${config.plan}`
      : invoice.plan
        ? `${invoice.plan.product} · ${invoice.plan.name}`
        : invoice.instance?.hostname ?? state.subject ?? invoice.description;
    const cycle = config?.cycle ?? invoice.cycle;
    if (cycle) {
      const cycleText =
        invoice.type === 'RENEW' && invoice.periods && invoice.periods > 0
          ? t('invoice.renewPeriods', { cycle: L.billingCycle[cycle], n: invoice.periods })
          : L.billingCycle[cycle];
      return `${target} · ${cycleText}`;
    }
    return target;
  })();

  const pendingHintKey = isPay
    ? state.kind === 'RENEW'
      ? 'invoice.payingHint.RENEW'
      : state.kind === 'TRAFFIC_RESET'
        ? 'invoice.payingHint.TRAFFIC_RESET'
        : 'invoice.payingHint.PURCHASE'
    : state.kind === 'RENEW'
      ? 'invoice.creatingHint.RENEW'
      : state.kind === 'TRAFFIC_RESET'
        ? 'invoice.creatingHint.TRAFFIC_RESET'
        : 'invoice.creatingHint.PURCHASE';

  const readyHintKey = isPay
    ? state.kind === 'RENEW'
      ? 'invoice.payRedirectHint.RENEW'
      : state.kind === 'TRAFFIC_RESET'
        ? 'invoice.payRedirectHint.TRAFFIC_RESET'
        : 'invoice.payRedirectHint.PURCHASE'
    : 'invoice.redirectingHint';

  const pendingPill = isPay && invoice
    ? `${invoice.no} · ${formatMoney(invoice.amount, currency)}`
    : state.subject;

  return (
    <div
      role="status"
      aria-live="polite"
      aria-busy={state.phase === 'creating' || state.phase === 'navigating'}
      data-phase={state.phase}
      data-mode={state.mode}
      className={cn(
        'fixed inset-0 z-[70] flex items-center justify-center p-4',
        exiting ? 'pointer-events-none' : 'pointer-events-auto',
      )}
    >
      {/* 柔和同色系幕布：只做透明度合成，避免全屏 backdrop-filter 导致低配设备掉帧 */}
      <div
        aria-hidden
        className={cn(
          'absolute inset-0 bg-bg/88',
          exiting ? 'invoice-backdrop-out' : 'invoice-backdrop-in',
        )}
      />

      <div
        className={cn(
          'relative w-full max-w-[23rem] overflow-hidden rounded-xl border border-line bg-surface shadow-card',
          exiting ? 'invoice-card-out' : 'invoice-card-in',
        )}
      >
        <div className="px-6 pt-6 pb-5 text-center">
          {/* 顶部状态徽章：处理中旋转环 → 完成弹性勾号 */}
          <div className="mx-auto mb-4 flex size-12 items-center justify-center">
            {showSuccess ? (
              <div
                key={`done-${state.runId}`}
                className="invoice-check-pop flex size-12 items-center justify-center rounded-full border border-success/25 bg-success-soft text-success-icon"
              >
                <svg viewBox="0 0 24 24" fill="none" className="size-5" aria-hidden>
                  <path
                    d="M5.5 12.5 10 17l8.5-9.5"
                    stroke="currentColor"
                    strokeWidth="2.25"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    pathLength={1}
                    className="invoice-check-stroke"
                  />
                </svg>
              </div>
            ) : (
              <div className="relative flex size-12 items-center justify-center rounded-full border border-line bg-surface-2 text-fg-2">
                {isPay ? <CreditCard className="size-5" aria-hidden /> : <ReceiptText className="size-5" aria-hidden />}
                <span
                  aria-hidden
                  className="pointer-events-none absolute -inset-px rounded-full border-2 border-transparent border-t-fg animate-spin"
                />
              </div>
            )}
          </div>

          <h2 className="text-[15px] leading-6 font-semibold tracking-tight text-fg">
            {showSuccess
              ? t(isPay ? 'invoice.paySuccess' : 'invoice.created')
              : t(isPay ? 'invoice.paying' : 'invoice.creating')}
          </h2>
          <p className="mt-1 text-xs leading-5 text-fg-3">
            {t(showSuccess ? readyHintKey : pendingHintKey)}
          </p>

          {/* 处理中展示当前业务或账单摘要，进入就绪态时平滑收起为下方结果预览条 */}
          {pendingPill && (
            <div
              className={cn(
                'grid transition-[grid-template-rows,opacity,margin] duration-250 ease-smooth',
                showSuccess ? 'mt-0 grid-rows-[0fr] opacity-0' : 'mt-3.5 grid-rows-[1fr] opacity-100',
              )}
            >
              <div className="min-h-0 overflow-hidden">
                <div className="inline-flex max-w-full items-center gap-1.5 rounded-md border border-line bg-surface-2 px-2.5 py-1 text-xs text-fg-2">
                  <span className="size-1.5 shrink-0 rounded-full bg-fg-3 animate-pulse" aria-hidden />
                  <span className={cn('truncate', isPay && 'font-mono tabular')}>{pendingPill}</span>
                </div>
              </div>
            </div>
          )}

          {/* 完成后平滑展开单号、金额预览条与快捷直达入口，退场期间保持高度稳定 */}
          <div
            className={cn(
              'grid transition-[grid-template-rows,opacity,margin] duration-300 ease-smooth',
              showSuccess ? 'mt-4 grid-rows-[1fr] opacity-100' : 'mt-0 grid-rows-[0fr] opacity-0',
            )}
          >
            <div className="min-h-0 overflow-hidden">
              {invoice && (
                <>
                  <div className="rounded-lg border border-line bg-surface-2 px-3.5 py-3 text-left">
                    <div className="flex items-baseline justify-between gap-3">
                      <span className="truncate font-mono text-xs font-medium text-fg-2">
                        {isPay && invoice.orderNo ? invoice.orderNo : invoice.no}
                      </span>
                      <span className="tabular shrink-0 text-[15px] font-semibold tracking-tight text-fg">
                        {formatMoney(invoice.amount, currency)}
                      </span>
                    </div>
                    <div className="mt-1 flex items-center justify-between gap-2 text-xs text-fg-3">
                      <span className="truncate">{summaryLine}</span>
                      <span className={cn('shrink-0', isPay && 'font-medium text-success-text')}>
                        {isPay ? t('invoice.paid') : t(invoiceTypeLabel[invoice.type])}
                      </span>
                    </div>
                  </div>
                  <div className="mt-3 flex justify-center">
                    <button
                      type="button"
                      disabled={state.phase !== 'ready'}
                      onClick={jumpNow}
                      className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs font-medium text-fg-3 transition-colors hover:bg-surface-2 hover:text-fg disabled:pointer-events-none disabled:opacity-60"
                    >
                      {t(isPay ? 'invoice.enterInstanceNow' : 'invoice.enterNow')}
                      <ArrowRight className="size-3.5" aria-hidden />
                    </button>
                  </div>
                </>
              )}
            </div>
          </div>
        </div>

        {/* 底部细进度轨：处理中平滑推进，就绪后无缝补满并转为状态绿 */}
        <div aria-hidden className="h-[2.5px] w-full overflow-hidden bg-surface-3">
          <div
            ref={barRef}
            key={showSuccess ? `ready-${state.runId}` : `create-${state.runId}`}
            style={{ '--invoice-progress-start': progressStart } as CSSProperties}
            className={cn(
              'h-full w-full origin-left',
              showSuccess ? 'invoice-progress-ready bg-success' : 'invoice-progress-creating bg-fg',
            )}
          />
        </div>
      </div>
    </div>
  );
}
