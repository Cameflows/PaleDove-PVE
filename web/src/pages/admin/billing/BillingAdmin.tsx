import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { ArrowDownRight, ArrowUpRight, Clock, Minus, Receipt, Search, Server, TrendingUp, Wallet } from 'lucide-react';
import { useDeferredValue, useMemo, useState, type ReactNode } from 'react';
import { Link, useSearchParams } from 'react-router';
import {
  BALANCE_LOG_TYPES,
  type AdminBillingOverviewDTO,
  type AdminBillingRecordsDTO,
  type BalanceLogDTO,
  type BalanceLogType,
  type BillingChange,
  type BillingRecordKind,
} from '../../../shared/index';
import { AmountText } from '@/components/billing/AmountText';
import { ChartCard, TimeSeries, type SeriesDef } from '@/components/charts';
import { PageHeader, Toolbar } from '@/components/page';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Badge, Card, CopyButton, Empty, ErrorState, PageLoading } from '@/components/ui/misc';
import { Select } from '@/components/ui/select';
import { DataTable, Pagination } from '@/components/ui/table';
import { Segmented, TabBar } from '@/components/ui/tabs';
import { useI18n } from '@/i18n';
import { api } from '@/lib/api';
import { cn } from '@/lib/cn';
import { dayjs, formatDate, formatMoney } from '@/lib/format';
import { useCurrency } from '@/lib/queries';
import { Stat, StatStrip } from '../catalog/product-ui';
import { AdminPayments, Orders } from './BillingFinance';
import { Invoices } from './Invoices';
import { PayChannels } from './PayChannels';
import { BillingMetrics, DiscountCell, billingTableClass, numericHeader } from './billing-ui';

type Tab = 'overview' | 'invoices' | 'orders' | 'records' | 'payment';
type LedgerView = 'balance' | 'payments';

function Line({ label, children }: { label: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-baseline justify-between gap-4 py-1 text-[13px]">
      <span className="min-w-0 text-fg-3">{label}</span>
      <span className="tabular shrink-0 font-medium text-fg">{children}</span>
    </div>
  );
}

function DetailPanel({ title, hint, children }: { title: ReactNode; hint?: ReactNode; children: ReactNode }) {
  return (
    <Card className="px-4 py-3.5 sm:px-5">
      <div className="mb-2.5 flex flex-wrap items-baseline justify-between gap-2 border-b border-line pb-2.5">
        <h2 className="text-sm font-semibold text-fg">{title}</h2>
        {hint && <span className="text-xs text-fg-3">{hint}</span>}
      </div>
      {children}
    </Card>
  );
}

function MonthMetric({
  label,
  value,
  previous,
  previousFull,
  change,
  hint,
}: {
  label: string;
  value: string;
  previous: string;
  previousFull: string;
  change: BillingChange;
  hint?: string;
}) {
  const { t } = useI18n();
  const currency = useCurrency();
  const difference = Number(change.difference);
  const direction = difference > 0 ? 'growth' : difference < 0 ? 'decline' : 'unchanged';
  const Icon = difference > 0 ? ArrowUpRight : difference < 0 ? ArrowDownRight : Minus;
  const m = (v: string | number) => formatMoney(v, currency);
  return (
    <section className="min-w-0 px-4 py-4 sm:px-5">
      <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
        <h2 className="text-sm font-medium text-fg-2">{label}</h2>
        {hint && <span className="text-xs text-fg-3">{hint}</span>}
      </div>
      <div className="mt-1.5 tabular text-2xl leading-8 font-semibold tracking-tight break-words text-fg">{m(value)}</div>
      <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs leading-5">
        <span className="text-fg-3">{t('billingAdmin.vsLastMonth')}</span>
        <span className={cn('inline-flex items-center gap-0.5 font-medium', difference > 0 ? 'text-success-text' : difference < 0 ? 'text-danger-text' : 'text-fg-2')}>
          <Icon aria-hidden="true" className="size-3.5" />
          {t(`billingAdmin.${direction}`)}
          {change.percent !== null && difference !== 0 && (
            <span className="ml-0.5 tabular">{change.percent === 0 ? '<0.1' : Math.abs(change.percent).toFixed(1)}%</span>
          )}
        </span>
        {difference !== 0 && (
          <span className="tabular text-fg-2">
            ({difference > 0 ? '+' : '−'}
            {m(Math.abs(difference))})
          </span>
        )}
        {change.percent === null && <span className="text-fg-3">{t(Number(previous) < 0 ? 'billingAdmin.negativeBaseline' : 'billingAdmin.zeroBaseline')}</span>}
      </div>
      <div className="mt-1 flex flex-wrap gap-x-4 gap-y-0.5 text-xs leading-5 text-fg-3">
        <span>
          {t('billingAdmin.lastMonthToDate')} <span className="tabular text-fg-2">{m(previous)}</span>
        </span>
        <span>
          {t('billingAdmin.lastFullMonth')} <span className="tabular text-fg-2">{m(previousFull)}</span>
        </span>
      </div>
    </section>
  );
}

const TREND_RANGES = [7, 14, 30] as const;

function RevenueTrendChart({ daily }: { daily: AdminBillingOverviewDTO['dailyTrend'] }) {
  const { t } = useI18n();
  const currency = useCurrency();
  const [days, setDays] = useState<(typeof TREND_RANGES)[number]>(30);
  const sliced = useMemo(
    () =>
      daily.slice(-days).map((d) => ({
        ...d,
        t: dayjs(d.date).valueOf(),
      })),
    [daily, days],
  );
  const sumIncome = sliced.reduce((acc, d) => acc + d.income, 0);
  const sumRecharge = sliced.reduce((acc, d) => acc + d.recharge, 0);
  const minIncome = sliced.reduce((acc, d) => Math.min(acc, d.income), 0);
  const series: SeriesDef[] = [
    { key: 'income', label: t('billingAdmin.trendIncome'), slot: 1 },
    { key: 'recharge', label: t('billingAdmin.trendRecharge'), slot: 2 },
  ];
  const m = (v: number | string) => formatMoney(v, currency);

  return (
    <ChartCard
      title={t('billingAdmin.trendTitle')}
      description={t('billingAdmin.trendDesc')}
      data={sliced}
      series={series}
      actions={<Segmented value={days} onChange={setDays} items={TREND_RANGES.map((d) => ({ value: d, label: t('adminDash.days', { n: d }) }))} />}
      summary={
        <div className="flex flex-wrap gap-x-5 gap-y-1 text-xs text-fg-3">
          <span>
            {t('billingAdmin.trendSumIncome', { amount: '' })}
            <span className="tabular font-semibold text-fg">{m(sumIncome)}</span>
          </span>
          <span>
            {t('billingAdmin.trendSumRecharge', { amount: '' })}
            <span className="tabular font-semibold text-fg">{m(sumRecharge)}</span>
          </span>
        </div>
      }
      table={[
        { header: t('common.time'), cell: (row) => row.date },
        { header: t('billingAdmin.trendIncome'), cell: (row) => m(row.income) },
        { header: t('billingAdmin.trendRecharge'), cell: (row) => m(row.recharge) },
        { header: t('billingAdmin.monthPaidOrders'), cell: (row) => t('billingAdmin.orders', { n: row.orders }) },
      ]}
    >
      <TimeSeries
        data={sliced}
        series={series}
        xFormatter={(ts) => dayjs(ts).format('MM-DD')}
        yFormatter={(v) => `${currency}${v}`}
        tooltipValue={(v) => m(v)}
        yDomain={minIncome < 0 ? [Math.floor(minIncome), 'auto'] : [0, 'auto']}
      />
    </ChartCard>
  );
}

function Overview() {
  const { t, L } = useI18n();
  const currency = useCurrency();
  const q = useQuery({
    queryKey: ['admin-billing-overview'],
    queryFn: () => api.get<AdminBillingOverviewDTO>('/admin/billing/overview'),
    refetchInterval: 60_000,
  });
  if (q.isLoading) return <PageLoading />;
  if (q.error || !q.data) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  const o = q.data;
  const m = (v: string | number) => formatMoney(v, currency);
  const productTotal = o.incomeByProduct.reduce((n, p) => n + Number(p.amount), 0);
  const amountWithCount = (amount: string, count: number) => (
    <>
      <span className="mr-2 text-xs font-normal text-fg-3">{t('billingAdmin.recordSum', { n: count })}</span>
      {m(amount)}
    </>
  );

  return (
    <div className="space-y-4">
      <StatStrip>
        <Stat
          icon={<TrendingUp />}
          label={t('billingAdmin.todayIncome')}
          value={m(o.income.today)}
          hint={t('billingAdmin.todayRecharge', { amount: m(o.recharge.today.amount) })}
        />
        <Stat
          icon={<Receipt />}
          label={t('billingAdmin.netIncome')}
          value={m(o.income.total)}
          hint={t('billingAdmin.incomeEquation', { gross: m(o.income.gross), refund: m(o.income.refund) })}
        />
        <Stat
          icon={<Wallet />}
          label={t('billingAdmin.userBalance')}
          value={m(o.balance.total)}
          hint={
            <>
              {t('billingAdmin.balanceUsers', { n: o.balance.users })} · {t('billingAdmin.manualNet')}{' '}
              <AmountText amount={o.adjust} currency={currency} />
            </>
          }
        />
        <Stat
          icon={<Clock />}
          label={t('billingAdmin.pendingOverview')}
          value={m(o.pendingInvoices?.amount ?? 0)}
          hint={
            <Link to="/admin/billing?tab=invoices&status=PENDING" className="hover:text-fg hover:underline">
              {t('billingAdmin.pendingOverviewHint', {
                invoices: o.pendingInvoices?.count ?? 0,
                payments: o.pendingPayments?.count ?? 0,
              })}
            </Link>
          }
        />
      </StatStrip>

      <Card className="grid divide-y divide-line sm:grid-cols-2 sm:divide-x sm:divide-y-0">
        <MonthMetric
          label={t('billingAdmin.monthIncome')}
          value={o.income.month}
          previous={o.income.lastMonthToDate}
          previousFull={o.income.lastMonth}
          change={o.income.change}
          hint={t('billingAdmin.incomeEquation', { gross: m(o.income.monthCharges.amount), refund: m(o.income.monthRefunds.amount) })}
        />
        <MonthMetric
          label={t('billingAdmin.monthRecharge')}
          value={o.recharge.month.amount}
          previous={o.recharge.lastMonthToDate.amount}
          previousFull={o.recharge.lastMonth.amount}
          change={o.recharge.change}
          hint={t('billingAdmin.rechargeCounts', { current: o.recharge.month.count, previous: o.recharge.lastMonthToDate.count })}
        />
      </Card>

      {o.dailyTrend && o.dailyTrend.length > 0 && <RevenueTrendChart daily={o.dailyTrend} />}

      <div className="grid gap-4 lg:grid-cols-2">
        <DetailPanel title={t('billingAdmin.monthStructure')} hint={t('billingAdmin.monthScope')}>
          <Line label={L.balanceLogType.PURCHASE}>{m(o.monthIncomeByType.purchase)}</Line>
          <Line label={L.balanceLogType.RENEW}>{m(o.monthIncomeByType.renew)}</Line>
          <Line label={t('billingAdmin.otherServiceCharges')}>{m(o.monthIncomeByType.other)}</Line>
          <div className="mt-1.5 border-t border-line pt-1.5">
            <Line label={t('billingAdmin.serviceCharges')}>{amountWithCount(o.income.monthCharges.amount, o.income.monthCharges.count)}</Line>
            <Line label={t('billingAdmin.refund')}>{amountWithCount(o.income.monthRefunds.amount, o.income.monthRefunds.count)}</Line>
            <Line label={t('billingAdmin.totalDiscount')}>
              <span className="text-xs font-normal text-fg-3">
                {t('billingAdmin.nightDiscount')} {m(o.discounts.nightMarket.amount)} · {t('billingAdmin.couponDiscount')} {m(o.discounts.coupon.amount)} ·{' '}
              </span>
              {m(o.discounts.total.amount)}
            </Line>
          </div>
        </DetailPanel>

        <DetailPanel title={t('billingAdmin.monthActivity')} hint={t('billingAdmin.monthScope')}>
          <Line label={t('billingAdmin.online')}>{amountWithCount(o.recharge.monthOnline.amount, o.recharge.monthOnline.count)}</Line>
          <Line label={L.balanceLogType.REDEEM}>{amountWithCount(o.recharge.monthRedeem.amount, o.recharge.monthRedeem.count)}</Line>
          <Line label={t('billingAdmin.totalRecharge')}>
            <span className="mr-2 text-xs font-normal text-fg-3">
              {t('billingAdmin.online')} {m(o.recharge.online)} · {L.balanceLogType.REDEEM} {m(o.recharge.redeem)}
            </span>
            {m(o.recharge.total.amount)}
          </Line>
          <div className="mt-1.5 border-t border-line pt-1.5">
            <Line label={t('billingAdmin.monthPaidOrders')}>{amountWithCount(o.monthOrders.amount, o.monthOrders.count)}</Line>
            <Line label={t('billingAdmin.orderTypeCounts', { new: o.monthOrders.newCount, renew: o.monthOrders.renewCount })}>
              <span className="text-xs font-normal text-fg-3">{t('billingAdmin.excludesFullRefunds')}</span>
            </Line>
            <Line label={t('billingAdmin.discountAmount')}>{amountWithCount(o.monthOrders.discount, o.monthOrders.discountedCount)}</Line>
          </div>
        </DetailPanel>

        <DetailPanel title={t('billingAdmin.byProduct')} hint={t('billingAdmin.cumulativePaidOrders')}>
          {o.incomeByProduct.length === 0 ? (
            <p className="py-6 text-sm text-fg-3">{t('billingAdmin.noIncome')}</p>
          ) : (
            <div className="space-y-1">
              {o.incomeByProduct.map((p) => (
                <div key={p.productId ?? 'custom'} className="py-1">
                  <div className="flex items-baseline justify-between gap-3 text-[13px]">
                    <span className="min-w-0 break-words text-fg-2">{p.name}</span>
                    <span className="tabular shrink-0 font-medium text-fg">{m(p.amount)}</span>
                  </div>
                  <div className="mt-1 flex items-center gap-3">
                    <div className="h-1.5 min-w-0 flex-1 overflow-hidden rounded-full bg-surface-3">
                      <div
                        className="h-full rounded-full bg-primary/75"
                        style={{ width: `${productTotal > 0 ? Math.min(100, (Number(p.amount) / productTotal) * 100) : 0}%` }}
                      />
                    </div>
                    <span className="tabular shrink-0 text-xs text-fg-3">{t('billingAdmin.orders', { n: p.count })}</span>
                  </div>
                </div>
              ))}
            </div>
          )}
          <p className="mt-2.5 text-xs leading-5 text-fg-3">{t('billingAdmin.discountNoDoubleCount')}</p>
        </DetailPanel>

        <DetailPanel title={t('billingAdmin.instanceHealth')} hint={t('billingAdmin.instanceTotal', { n: o.instances.total })}>
          <div className="grid grid-cols-2 gap-x-6 gap-y-0.5 sm:grid-cols-2">
            <Line label={t('billingAdmin.instActive')}>{o.instances.active}</Line>
            <Line label={t('billingAdmin.autoRenew')}>{o.instances.autoRenew}</Line>
            <Line label={t('billingAdmin.paid')}>{o.instances.paid}</Line>
            <Line label={t('billingAdmin.free')}>{o.instances.free}</Line>
            <Line label={t('billingAdmin.expiringSoon')}>
              <span className={cn(o.instances.expiringSoon > 0 && 'text-warning-text')}>{o.instances.expiringSoon}</span>
            </Line>
            <Line label={t('billingAdmin.instExpired')}>
              <span className={cn(o.instances.expired > 0 && 'text-danger-text')}>{o.instances.expired}</span>
            </Line>
          </div>
          <div className="mt-1.5 border-t border-line pt-1.5">
            <Line label={t('billingAdmin.instSuspended')}>
              <span className={cn(o.instances.suspended > 0 && 'text-warning-text')}>{o.instances.suspended}</span>
            </Line>
          </div>
        </DetailPanel>
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2 text-xs leading-5 text-fg-3">
        <span>{t('billingAdmin.incomeScope')}</span>
        <span>
          <Server className="mr-1 inline size-3 align-[-1px]" />
          {t('billingAdmin.reportAsOf', { time: formatDate(o.period.asOf) })}
        </span>
      </div>
    </div>
  );
}

const RECORD_TYPES: Record<BillingRecordKind, readonly BalanceLogType[]> = {
  all: BALANCE_LOG_TYPES,
  recharge: ['RECHARGE', 'REDEEM', 'ADJUST'],
  charge: ['PURCHASE', 'RENEW', 'REFUND', 'TRANSFER', 'TRAFFIC', 'SWITCH', 'MARKET', 'ADJUST'],
};

/** 余额明细 / 充值记录 / 扣费记录共用同一资金口径。 */
function BalanceLedger({ kind, onKindChange }: { kind: BillingRecordKind; onKindChange: (kind: BillingRecordKind) => void }) {
  const { t, L } = useI18n();
  const currency = useCurrency();
  const [type, setType] = useState<BalanceLogType | 'all'>('all');
  const [search, setSearch] = useState('');
  const q = useDeferredValue(search.trim());
  const [page, setPage] = useState(1);

  const list = useQuery({
    queryKey: ['admin-billing-records', kind, type, q, page],
    queryFn: () =>
      api.get<AdminBillingRecordsDTO>('/admin/billing/records', {
        kind,
        type: type === 'all' ? undefined : type,
        q: q || undefined,
        page,
        pageSize: 20,
      }),
    placeholderData: keepPreviousData,
  });

  const canReset = !!(search || type !== 'all' || kind !== 'all');
  const reset = () => {
    setSearch('');
    setType('all');
    onKindChange('all');
    setPage(1);
  };

  const m = (v?: string) => (v === undefined ? '—' : formatMoney(v, currency));
  const typeLabel = (ty: BalanceLogType) =>
    ty === 'ADJUST' && kind !== 'all' ? t(kind === 'recharge' ? 'billingAdmin.adjustAdd' : 'billingAdmin.adjustSub') : L.balanceLogType[ty];

  const detail = (l: BalanceLogDTO) => (
    <div className="max-w-sm space-y-0.5 break-words">
      <div className="font-medium text-fg">{l.order?.plan ?? l.description ?? typeLabel(l.type)}</div>
      {l.order && (
        <div className="text-xs text-fg-3">
          {[l.order.hostname, l.order.type && L.instanceType[l.order.type], L.billingCycle[l.order.cycle]].filter(Boolean).join(' · ')}
        </div>
      )}
      {l.order && l.type === 'REFUND' && <div className="text-xs text-fg-3">{l.description}</div>}
      {l.ref && (
        <div className="inline-flex items-center gap-1 font-mono text-xs break-all text-fg-3">
          {l.ref}
          <CopyButton value={l.ref} />
        </div>
      )}
    </div>
  );

  const payment = (l: BalanceLogDTO) => {
    if (l.payment)
      return (
        <div className="space-y-0.5 text-xs">
          <div className="font-medium break-words text-fg">{l.payment.channelName ?? t('billingAdmin.unknownChannel')}</div>
          <div className="text-fg-3">{l.payment.methodName}</div>
        </div>
      );
    if (l.type === 'RECHARGE') return <span className="text-xs text-fg-3">{t('billingAdmin.unknownPayment')}</span>;
    if (l.type === 'REDEEM' || l.type === 'ADJUST') return <span className="text-fg-2">{typeLabel(l.type)}</span>;
    return <span className="text-fg-4">—</span>;
  };

  return (
    <>
      {!list.error && (
        <BillingMetrics
          busy={list.isFetching}
          className={cn('border-b border-line', kind === 'recharge' && 'lg:grid-cols-2')}
          items={
            kind === 'recharge'
              ? [
                  { label: t('billingAdmin.creditTotal'), value: m(list.data?.creditTotal), hint: t('billingAdmin.kindHint.recharge') },
                  { label: t('billingAdmin.matchingRecords'), value: list.data?.total ?? '—', hint: t('billingAdmin.filteredTotals') },
                ]
              : [
                  { label: t('billingAdmin.debitTotal'), value: m(list.data?.debitTotal), hint: t('billingAdmin.debitHint') },
                  {
                    label: t(kind === 'charge' ? 'billingAdmin.returnedTotal' : 'billingAdmin.creditTotal'),
                    value: m(list.data?.creditTotal),
                    hint: t(kind === 'charge' ? 'billingAdmin.returnedHint' : 'billingAdmin.creditHint'),
                  },
                  { label: t('billingAdmin.netChange'), value: list.data ? <AmountText amount={list.data.sum} currency={currency} /> : '—', hint: t('billingAdmin.netHint') },
                  { label: t('billingAdmin.matchingRecords'), value: list.data?.total ?? '—', hint: t('billingAdmin.filteredTotals') },
                ]
          }
        />
      )}
      <Toolbar
        right={
          list.isFetching && (
            <span aria-live="polite" className="pt-2 text-xs text-fg-3">
              {t('common.loading')}
            </span>
          )
        }
      >
        <Select<BillingRecordKind>
          aria-label={t('billingAdmin.recordScope')}
          className="sm:w-40"
          value={kind}
          onChange={(next) => {
            onKindChange(next);
            setType('all');
            setPage(1);
          }}
          options={(['all', 'recharge', 'charge'] as const).map((value) => ({
            value,
            label: t(`billingAdmin.scope.${value}`),
            description: t(`billingAdmin.kindHint.${value}`),
          }))}
        />
        <Select<BalanceLogType | 'all'>
          aria-label={t('common.type')}
          className="sm:w-44"
          value={type}
          onChange={(v) => {
            setType(v);
            setPage(1);
          }}
          options={[
            { value: 'all', label: t('common.all'), description: t(`billingAdmin.kindHint.${kind}`) },
            ...RECORD_TYPES[kind].map((ty) => ({ value: ty, label: typeLabel(ty), description: t(`billingAdmin.typeHint.${ty}`) })),
          ]}
        />
        <div className="relative min-w-0 sm:w-80">
          <Search className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-fg-3" />
          <Input
            aria-label={t('billingAdmin.search')}
            className="pl-9"
            value={search}
            maxLength={100}
            placeholder={t('billingAdmin.search')}
            onChange={(e) => {
              setSearch(e.target.value);
              setPage(1);
            }}
          />
        </div>
        {canReset && (
          <Button variant="ghost" onClick={reset}>
            {t('common.reset')}
          </Button>
        )}
      </Toolbar>
      {list.error ? (
        <ErrorState error={list.error} onRetry={() => list.refetch()} />
      ) : (
        <DataTable
          rows={list.data?.items}
          loading={list.isLoading}
          refreshing={list.isFetching}
          rowKey={(l) => l.id}
          empty={<Empty title={t(kind === 'all' ? 'billing.noLogs' : kind === 'recharge' ? 'billingAdmin.noRecharge' : 'billingAdmin.noCharge')} />}
          columns={[
            { key: 'desc', header: t(kind === 'recharge' ? 'billingAdmin.sourceDetail' : 'billingAdmin.orderProduct'), mobile: 'title', className: 'min-w-44', cell: detail },
            {
              key: 'user',
              header: t('common.user'),
              cell: (l) =>
                l.user ? (
                  <Link to={`/admin/users/${l.user.id}`} className="font-medium text-fg-2 hover:text-fg hover:underline">
                    {l.user.username}
                  </Link>
                ) : (
                  <span className="text-fg-4">—</span>
                ),
            },
            { key: 'type', header: t('common.type'), cell: (l) => <Badge tone="neutral">{typeLabel(l.type)}</Badge> },
            ...(kind !== 'charge' ? [{ key: 'payment', header: t('billingAdmin.paymentDetail'), mobile: 'full' as const, cell: payment }] : []),
            ...(kind === 'recharge'
              ? [
                  {
                    key: 'paid',
                    header: numericHeader(t('billingAdmin.paymentPaid')),
                    cell: (l: BalanceLogDTO) =>
                      l.payment ? (
                        <div className="space-y-0.5 md:text-right">
                          <div className="tabular font-medium whitespace-nowrap text-fg">
                            {l.payment.payAmount} {l.payment.currency.toUpperCase()}
                          </div>
                          <div className="text-xs whitespace-nowrap text-fg-3">
                            {t('billingAdmin.fee')} {m(l.payment.fee)}
                          </div>
                        </div>
                      ) : (
                        <span className="block text-fg-4 md:text-right">—</span>
                      ),
                  },
                ]
              : [
                  {
                    key: 'discount',
                    header: numericHeader(t('billingAdmin.discountAmount')),
                    cell: (l: BalanceLogDTO) =>
                      l.order && l.type !== 'REFUND' ? (
                        <DiscountCell discount={l.order.discount} source={l.order.discountSource} code={l.order.couponCode} currency={currency} />
                      ) : (
                        <span className="block text-fg-4 md:text-right">—</span>
                      ),
                  },
                ]),
            {
              key: 'amount',
              header: numericHeader(t(kind === 'recharge' ? 'billingAdmin.credited' : 'billingAdmin.balanceChange')),
              cell: (l) => (
                <div className="md:text-right">
                  <AmountText amount={l.amount} currency={currency} />
                  {l.order && l.type !== 'REFUND' && (
                    <div className="mt-0.5 text-xs whitespace-nowrap text-fg-3">
                      {t('billingAdmin.originalAmount')} {formatMoney(Number(l.order.amount) + Number(l.order.discount), currency)}
                    </div>
                  )}
                </div>
              ),
            },
            {
              key: 'after',
              header: numericHeader(t('billingAdmin.balanceAfter')),
              cell: (l) => <span className="tabular block whitespace-nowrap text-fg-2 md:text-right">{m(l.balanceAfter)}</span>,
            },
            {
              key: 'time',
              header: t('common.time'),
              cell: (l) => (
                <span className="tabular text-xs whitespace-nowrap text-fg-3">
                  {formatDate(l.createdAt, 'YYYY-MM-DD')}
                  <br />
                  {formatDate(l.createdAt, 'HH:mm:ss')}
                </span>
              ),
            },
          ]}
        />
      )}
      {list.data && <Pagination page={page} pageSize={20} total={list.data.total} onChange={setPage} />}
    </>
  );
}

export default function AdminBilling() {
  const { t } = useI18n();
  const [params, setParams] = useSearchParams();
  const requested = params.get('tab');
  const legacyKind = requested === 'all' || requested === 'recharge' || requested === 'charge' ? requested : null;
  const legacyOrdersView = requested === 'invoices' && params.get('view') === 'orders';

  const tab: Tab = legacyOrdersView || requested === 'orders'
    ? 'orders'
    : requested === 'invoices'
      ? 'invoices'
      : legacyKind || requested === 'records' || requested === 'payments'
        ? 'records'
        : requested === 'payment'
          ? 'payment'
          : 'overview';

  const ledger: LedgerView = requested === 'payments' || params.get('ledger') === 'payments' ? 'payments' : 'balance';
  const kindParam = legacyKind ?? params.get('kind');
  const kind: BillingRecordKind = kindParam === 'recharge' || kindParam === 'charge' ? kindParam : 'all';

  const setTab = (next: Tab) => {
    const p = new URLSearchParams();
    if (next !== 'overview') p.set('tab', next);
    setParams(p, { replace: true });
  };

  return (
    <>
      <div className="[&>div]:mb-4">
        <PageHeader title={t('nav.admin.billing')} description={t('billingAdmin.subtitle')} />
      </div>
      <TabBar<Tab>
        value={tab}
        onChange={setTab}
        className="mb-4"
        listClassName="flex-wrap overflow-x-visible overflow-y-visible gap-1 [&>button]:px-2 sm:gap-1.5 sm:[&>button]:px-3"
        items={[
          { value: 'overview', label: t('billingAdmin.tabOverview') },
          { value: 'invoices', label: t('billingAdmin.tabInvoices') },
          { value: 'orders', label: t('billingAdmin.tabOrders') },
          { value: 'records', label: t('billingAdmin.tabRecords') },
          { value: 'payment', label: t('payAdmin.channels') },
        ]}
      />
      <div key={tab} className="panel-enter">
        {tab === 'overview' ? (
          <Overview />
        ) : tab === 'invoices' ? (
          <Card className={cn('overflow-hidden', billingTableClass)}>
            <Invoices />
          </Card>
        ) : tab === 'orders' ? (
          <Card className={cn('overflow-hidden', billingTableClass)}>
            <Orders />
          </Card>
        ) : tab === 'payment' ? (
          <PayChannels />
        ) : (
          <Card className={cn('overflow-hidden', billingTableClass)}>
            <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line bg-surface-2/30 px-4 py-2.5 sm:px-5">
              <Select<LedgerView>
                aria-label={t('billingAdmin.ledgerMode')}
                className="sm:w-52"
                value={ledger}
                onChange={(next) =>
                  setParams({ tab: 'records', ...(next === 'payments' ? { ledger: 'payments' } : {}) }, { replace: true })
                }
                options={[
                  { value: 'balance', label: t('billingAdmin.ledgerBalance'), description: t('billingAdmin.ledgerBalanceDesc') },
                  { value: 'payments', label: t('billingAdmin.ledgerPayments'), description: t('billingAdmin.ledgerPaymentsDesc') },
                ]}
              />
              <span className="text-xs text-fg-3">
                {t(ledger === 'balance' ? 'billingAdmin.ledgerBalanceDesc' : 'billingAdmin.ledgerPaymentsDesc')}
              </span>
            </div>
            {ledger === 'payments' ? (
              <AdminPayments />
            ) : (
              <BalanceLedger
                key={kind}
                kind={kind}
                onKindChange={(next) => setParams({ tab: 'records', ...(next !== 'all' ? { kind: next } : {}) }, { replace: true })}
              />
            )}
          </Card>
        )}
      </div>
    </>
  );
}
