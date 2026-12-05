import { ArrowRight, CalendarClock, CircleAlert, Wallet } from 'lucide-react';
import { useEffect, useState, type ReactNode } from 'react';
import { CYCLE_MONTHS, type CouponQuoteDTO, type InvoiceDTO } from '../../shared/index';
import { CouponInput } from '@/components/CouponInput';
import { Button } from '@/components/ui/button';
import { Modal } from '@/components/ui/dialog';
import { useCreateInvoice } from '@/hooks/create-invoice';
import { useInstanceApiPath, type AnyInstance } from '@/hooks/instances';
import { useI18n } from '@/i18n';
import { api } from '@/lib/api';
import { cn } from '@/lib/cn';
import { daysLeft, daysLeftText, formatDate, formatMoney, monthsLabel } from '@/lib/format';
import { useCurrency, useMe } from '@/lib/queries';
import { renewalEstimate } from '@/lib/renewal';
import { toast } from '@/lib/toast';

const PERIODS = [1, 2, 3, 6, 12] as const;

function SummaryRow({ label, children, className }: { label: ReactNode; children: ReactNode; className?: string }) {
  return (
    <div className={cn('flex items-baseline justify-between gap-4 text-[13px]', className)}>
      <dt className="min-w-0 text-fg-3">{label}</dt>
      <dd className="tabular shrink-0 font-medium text-fg">{children}</dd>
    </div>
  );
}

/** 实例续费弹窗：选择续费时长、核对到期时间与费用明细，提交后生成续费账单并平滑进入支付页。 */
export function RenewalDialog({ inst, open, onClose }: { inst: AnyInstance; open: boolean; onClose: () => void }) {
  const { t, L } = useI18n();
  const currency = useCurrency();
  const me = useMe();
  const instancePath = useInstanceApiPath(inst.id);
  const [periods, setPeriods] = useState<number>(1);
  const [coupon, setCoupon] = useState<CouponQuoteDTO | null>(null);
  const [quoting, setQuoting] = useState(false);

  // 每次打开弹窗时恢复默认 1 周期并清空未提交的优惠码
  useEffect(() => {
    if (!open) return;
    setPeriods(1);
    setCoupon(null);
    setQuoting(false);
  }, [open, inst.id]);

  const estimate = renewalEstimate(inst, periods, me.data?.balance ?? null, coupon);
  const m = (value: string | number) => formatMoney(value, currency);
  const deleted = inst.status === 'DELETED' || inst.status === 'DELETING';
  const notProvisioned = inst.status === 'CREATING';
  const unavailable = deleted || notProvisioned;
  const insufficient = estimate.shortfall !== null && estimate.shortfall > 0;
  const pricing = quoting || estimate.quoteStale;
  const boundTotal = (Math.round(Number(inst.renewPrice) * 100) * periods) / 100;
  const couponExtra = Math.round((estimate.total - boundTotal) * 100) / 100;
  const left = daysLeft(inst.expiresAt);
  const duration = monthsLabel(CYCLE_MONTHS[inst.billingCycle] * periods);

  const renew = useCreateInvoice({
    kind: 'RENEW',
    subject: (body: { periods: number; couponCode?: string }) => `${inst.hostname} · ${monthsLabel(CYCLE_MONTHS[inst.billingCycle] * body.periods)}`,
    mutationFn: (body: { periods: number; couponCode?: string }) => api.post<{ invoice: InvoiceDTO }>(`${instancePath}/renew`, body),
    onCreated: () => {
      setCoupon(null);
      onClose();
    },
    onError: (error) => toast.fromError(error, t('settings.renewFailed')),
  });

  const busy = renew.isPending;

  const submit = () => {
    if (busy || unavailable || pricing) return;
    if (me.isError && !me.data) {
      void me.refetch();
      return;
    }
    if (!me.data) return;
    renew.mutate({ periods, couponCode: coupon?.code });
  };

  return (
    <Modal
      open={open}
      onOpenChange={(next) => {
        if (!next && !busy) onClose();
      }}
      size="lg"
      title={
        <span className="inline-flex items-center gap-2">
          <CalendarClock aria-hidden="true" className="size-4 text-fg-3" />
          {t('renewal.title')}
        </span>
      }
      description={`${inst.plan?.name ?? t('renewal.currentInstance')} · ${inst.hostname} · ${inst.region}`}
      footer={
        <div className="flex w-full flex-wrap items-center justify-end gap-2">
          {!unavailable && (
            <span className="mr-auto hidden text-xs text-fg-3 sm:inline">
              {t(estimate.total === 0 && !pricing ? 'renewal.freeHint' : 'renewal.paymentHint')}
            </span>
          )}
          <Button onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button
            variant="primary"
            loading={busy}
            loadingText={renew.loadingText}
            disabled={busy || unavailable || pricing || (!me.data && !me.isError)}
            onClick={submit}
          >
            {me.isError && !me.data ? t('common.retry') : t('settings.renewNow')}
          </Button>
        </div>
      }
    >
      <div className="space-y-4">
        {/* 续费时长选择 */}
        <div>
          <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
            <span className="text-xs font-medium text-fg-2">{t('settings.duration')}</span>
            <div className="flex items-center gap-3 text-xs">
              <span className="tabular font-medium text-fg">
                {m(inst.renewPrice)} <span className="font-normal text-fg-3">/ {L.billingCycle[inst.billingCycle]}</span>
              </span>
              <span className={cn('inline-flex items-center gap-1.5', left <= 0 ? 'text-danger-text' : left <= 7 ? 'text-warning-text' : 'text-fg-3')}>
                <span className="size-1.5 rounded-full bg-current" aria-hidden="true" />
                {daysLeftText(inst.expiresAt)}
              </span>
            </div>
          </div>
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
            {PERIODS.map((n) => {
              const selected = periods === n;
              const est = (Math.round(Number(inst.renewPrice) * 100) * n) / 100;
              return (
                <button
                  key={n}
                  type="button"
                  data-no-press
                  disabled={busy || unavailable || quoting}
                  onClick={() => setPeriods(n)}
                  className={cn(
                    'flex flex-col items-start rounded-lg border px-3 py-2.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50',
                    selected
                      ? 'border-fg bg-surface-2/80 ring-1 ring-fg'
                      : 'border-line bg-surface hover:border-line-strong hover:bg-surface-2/40',
                  )}
                >
                  <span className="text-[13px] font-semibold text-fg">{monthsLabel(CYCLE_MONTHS[inst.billingCycle] * n)}</span>
                  <span className="tabular mt-0.5 text-xs text-fg-3">{m(est)}</span>
                </button>
              );
            })}
          </div>
          <p className="mt-1.5 text-xs leading-5 text-fg-3">{t('renewal.cycleFixed', { cycle: L.billingCycle[inst.billingCycle] })}</p>
        </div>

        {/* 到期时间变化 */}
        <div className="rounded-lg border border-line bg-surface-2/50 px-3.5 py-3">
          <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
            <dl className="min-w-0 flex-1">
              <dt className="text-[11px] text-fg-3">{t('renewal.currentExpiry')}</dt>
              <dd className="tabular mt-0.5 text-[13px] text-fg-2">{formatDate(inst.expiresAt)}</dd>
            </dl>
            <ArrowRight aria-hidden="true" className="size-4 shrink-0 text-fg-4 max-sm:hidden" />
            <dl className="min-w-0 flex-1">
              <dt className="text-[11px] text-fg-3">{t('renewal.newExpiry')}</dt>
              <dd className="tabular mt-0.5 text-[13px] font-semibold text-fg">{formatDate(estimate.renewedUntil)}</dd>
            </dl>
          </div>
          {estimate.expired && <p className="mt-2 text-xs leading-5 text-warning-text">{t('renewal.expiredHint')}</p>}
        </div>

        {/* 夜市价提示 / 优惠码 */}
        {inst.nightRenewPrice != null && (
          <p className="text-xs leading-5 text-fg-3">{t('night.recurringRenewHint', { amount: m(inst.nightRenewPrice), cycle: L.billingCycle[inst.billingCycle] })}</p>
        )}
        {estimate.original > 0 && !unavailable && inst.nightRenewPrice == null && (
          <div>
            <CouponInput
              target={{ kind: 'RENEW', instanceId: inst.id, periods }}
              refreshKey={`${inst.price}:${inst.renewPrice}`}
              value={coupon}
              onChange={setCoupon}
              onPendingChange={setQuoting}
              disabled={busy}
              currency={currency}
            />
            {inst.renewCoupon && !coupon && (
              <p className="mt-2 text-xs leading-5 text-fg-3">
                {t('coupon.boundRenew', { code: inst.renewCoupon.code, price: m(inst.renewPrice), cycle: L.billingCycle[inst.billingCycle] })}
              </p>
            )}
            {coupon && <p className="mt-2 text-xs leading-5 text-fg-3">{t(coupon.mode === 'RECURRING' ? 'renewal.recurringCoupon' : 'renewal.onceCoupon')}</p>}
            {coupon && inst.renewCoupon && !pricing && couponExtra > 0 && (
              <p className="mt-2 text-xs leading-5 text-warning-text">{t('renewal.betterBoundCoupon', { amount: m(couponExtra) })}</p>
            )}
          </div>
        )}

        {/* 费用与余额汇总 */}
        <div className="rounded-lg border border-line bg-surface-2/40 px-4 py-3.5">
          <dl className="space-y-2">
            <SummaryRow label={t('renewal.original', { duration })}>{m(estimate.original)}</SummaryRow>
            {(estimate.discount > 0 || pricing) && (
              <SummaryRow label={t('renewal.discount')}>
                <span className={pricing ? 'text-fg-3' : 'text-success-text'}>{pricing ? '—' : `−${m(estimate.discount)}`}</span>
              </SummaryRow>
            )}
          </dl>
          <div className="mt-3 flex flex-wrap items-baseline justify-between gap-2 border-t border-line pt-3" aria-live="polite" aria-busy={pricing}>
            <span className="text-[13px] font-medium text-fg-2">{t('settings.amount')}</span>
            <span className="tabular text-2xl leading-8 font-semibold tracking-tight text-fg">
              {pricing ? <span className="text-sm font-normal text-fg-3">{t('renewal.quoting')}</span> : m(estimate.total)}
            </span>
          </div>
          <dl className="mt-3 grid gap-x-6 gap-y-1.5 border-t border-line pt-3 sm:grid-cols-2">
            <SummaryRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Wallet aria-hidden="true" className="size-3.5" />
                  {t('renewal.balance')}
                </span>
              }
            >
              {me.data ? m(me.data.balance) : '—'}
            </SummaryRow>
            <SummaryRow label={t(insufficient ? 'renewal.shortfall' : 'renewal.balanceAfter')}>
              <span className={insufficient ? 'text-danger-text' : undefined}>
                {pricing || !me.data ? '—' : m(insufficient ? estimate.shortfall ?? 0 : estimate.balanceAfter ?? 0)}
              </span>
            </SummaryRow>
          </dl>
        </div>

        {unavailable ? (
          <p className="flex items-start gap-1.5 text-xs leading-5 text-fg-3">
            <CircleAlert aria-hidden="true" className="mt-0.5 size-3.5 shrink-0" />
            {t(deleted ? 'renewal.deletedHint' : 'renewal.provisioningHint')}
          </p>
        ) : me.isError ? (
          <p className="text-xs leading-5 text-danger-text">{t('renewal.balanceUnavailable')}</p>
        ) : null}
      </div>
    </Modal>
  );
}
