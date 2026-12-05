import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Check, Search } from 'lucide-react';
import { useDeferredValue, useState } from 'react';
import { Link } from 'react-router';
import {
  BILLING_CYCLES,
  PAYMENT_STATUSES,
  type AdminOrdersDTO,
  type AdminPaymentsDTO,
  type BillingCycle,
  type OrderStatus,
  type OrderType,
  type PaymentDTO,
  type PaymentGateway,
  type PaymentStatus,
} from '../../../shared/index';
import { Toolbar } from '@/components/page';
import { PaymentStatusBadge } from '@/components/status';
import { Button } from '@/components/ui/button';
import { useConfirm } from '@/components/ui/confirm';
import { Input } from '@/components/ui/input';
import { Badge, CopyButton, Empty, ErrorState, Tag } from '@/components/ui/misc';
import { Select } from '@/components/ui/select';
import { DataTable, Pagination } from '@/components/ui/table';
import { useI18n } from '@/i18n';
import { api, errorText } from '@/lib/api';
import { formatDate, formatMoney } from '@/lib/format';
import { useCurrency } from '@/lib/queries';
import { toast } from '@/lib/toast';
import { BillingMetrics, DiscountCell, numericHeader } from './billing-ui';

/** 订单金额包含已全退订单，退款单独列出；真实资金变动以余额流水为准。 */
export function Orders() {
  const { t, L } = useI18n();
  const currency = useCurrency();
  const [search, setSearch] = useState('');
  const q = useDeferredValue(search.trim());
  const [status, setStatus] = useState<OrderStatus | 'all'>('all');
  const [type, setType] = useState<OrderType | 'all'>('all');
  const [cycle, setCycle] = useState<BillingCycle | 'all'>('all');
  const [page, setPage] = useState(1);

  const list = useQuery({
    queryKey: ['admin-orders', q, status, type, cycle, page],
    queryFn: () =>
      api.get<AdminOrdersDTO>('/admin/orders', {
        q: q || undefined,
        status: status === 'all' ? undefined : status,
        type: type === 'all' ? undefined : type,
        cycle: cycle === 'all' ? undefined : cycle,
        page,
        pageSize: 20,
      }),
    placeholderData: keepPreviousData,
  });

  const canReset = !!(search || status !== 'all' || type !== 'all' || cycle !== 'all');
  const reset = () => {
    setSearch('');
    setStatus('all');
    setType('all');
    setCycle('all');
    setPage(1);
  };
  const m = (value?: string) => (value === undefined ? '—' : formatMoney(value, currency));

  return (
    <>
      {!list.error && (
        <BillingMetrics
          busy={list.isFetching}
          className="border-b border-line"
          items={[
            { label: t('billingAdmin.orderPaidTotal'), value: m(list.data?.amountTotal), hint: t('billingAdmin.orderPaidHint') },
            { label: t('billingAdmin.discountAmount'), value: m(list.data?.discountTotal), hint: t('billingAdmin.orderDiscountHint') },
            { label: t('billingAdmin.refundedOrders'), value: m(list.data?.refundedTotal), hint: t('billingAdmin.refundedOrdersHint') },
            { label: t('billingAdmin.matchingRecords'), value: list.data?.total ?? '—', hint: t('billingAdmin.filteredTotals') },
          ]}
        />
      )}
      <Toolbar
        right={
          <span aria-live="polite" className="pt-2 text-xs text-fg-3">
            {list.isFetching ? t('common.loading') : t('billingAdmin.orderLedgerHint')}
          </span>
        }
      >
        <Select<OrderStatus | 'all'>
          aria-label={t('common.status')}
          className="sm:w-40"
          value={status}
          onChange={(value) => {
            setStatus(value);
            setPage(1);
          }}
          options={[
            { value: 'all', label: t('common.all'), description: t('billingAdmin.allOrdersHint') },
            { value: 'PAID', label: t('common.paid'), description: t('billingAdmin.paidOrdersHint') },
            { value: 'REFUNDED', label: t('common.refunded'), description: t('billingAdmin.refundedOrdersHint') },
          ]}
        />
        <Select<OrderType | 'all'>
          aria-label={t('common.type')}
          className="sm:w-40"
          value={type}
          onChange={(value) => {
            setType(value);
            setPage(1);
          }}
          options={[
            { value: 'all', label: t('billing.allOrderTypes'), description: t('billing.orderTypeDesc.ALL') },
            { value: 'NEW', label: t('common.orderNew'), description: t('billing.orderTypeDesc.NEW') },
            { value: 'RENEW', label: t('common.orderRenew'), description: t('billing.orderTypeDesc.RENEW') },
          ]}
        />
        <Select<BillingCycle | 'all'>
          aria-label={t('store.cycle')}
          className="sm:w-36"
          value={cycle}
          onChange={(value) => {
            setCycle(value);
            setPage(1);
          }}
          options={[
            { value: 'all', label: t('billingAdmin.allCycles'), description: t('billingAdmin.allCyclesDesc') },
            ...BILLING_CYCLES.map((c) => ({
              value: c,
              label: L.billingCycle[c],
              description: t('billingAdmin.cycleFilterDesc', { cycle: L.billingCycle[c] }),
            })),
          ]}
        />
        <div className="relative min-w-0 sm:w-72">
          <Search className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-fg-3" />
          <Input
            aria-label={t('finance.searchOrders')}
            className="pl-9"
            placeholder={t('finance.searchOrders')}
            value={search}
            maxLength={100}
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
          rowKey={(o) => o.id}
          empty={<Empty title={t('billing.noOrders')} action={canReset ? <Button size="sm" onClick={reset}>{t('common.reset')}</Button> : undefined} />}
          columns={[
            {
              key: 'desc',
              header: t('billingAdmin.orderProduct'),
              mobile: 'title',
              className: 'min-w-44',
              cell: (o) => (
                <div className="max-w-sm space-y-1 break-words">
                  <div className="font-medium text-fg">{o.plan ? `${o.plan.product} / ${o.plan.name}` : (o.description ?? t('billingAdmin.customInstance'))}</div>
                  <div className="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs text-fg-3">
                    <Tag tone={o.type === 'NEW' ? 'primary' : 'neutral'}>{o.type === 'NEW' ? t('common.orderNew') : t('common.orderRenew')}</Tag>
                    {o.instance && (
                      o.instanceId ? (
                        <Link to={`/admin/instances/${o.instanceId}`} className="font-mono text-fg-2 hover:text-fg hover:underline">
                          {o.instance.hostname}
                        </Link>
                      ) : (
                        <span className="font-mono text-fg-2">{o.instance.hostname}</span>
                      )
                    )}
                    <span>· {L.billingCycle[o.cycle]}</span>
                    {o.instance && <span>· {L.instanceType[o.instance.type]}</span>}
                  </div>
                  {o.plan && o.type === 'RENEW' && o.description && <div className="text-xs text-fg-3">{o.description}</div>}
                </div>
              ),
            },
            {
              key: 'user',
              header: t('common.user'),
              cell: (o) =>
                o.user ? (
                  <Link to={`/admin/users/${o.user.id}`} className="font-medium text-fg-2 hover:text-fg hover:underline">
                    {o.user.username}
                  </Link>
                ) : (
                  <span className="text-fg-4">—</span>
                ),
            },
            {
              key: 'original',
              header: numericHeader(t('billingAdmin.originalAmount')),
              cell: (o) => <span className="tabular block whitespace-nowrap text-fg-3 md:text-right">{formatMoney(Number(o.amount) + Number(o.discount), currency)}</span>,
            },
            {
              key: 'discount',
              header: numericHeader(t('billingAdmin.discountAmount')),
              cell: (o) => <DiscountCell discount={o.discount} source={o.discountSource} code={o.couponCode} currency={currency} />,
            },
            {
              key: 'amount',
              header: numericHeader(t('billingAdmin.orderPaid')),
              cell: (o) => <span className="tabular block font-semibold whitespace-nowrap text-fg md:text-right">{m(o.amount)}</span>,
            },
            {
              key: 'status',
              header: t('common.status'),
              cell: (o) => (
                <Badge tone={o.status === 'PAID' ? 'success' : 'warning'} dot>
                  {o.status === 'PAID' ? t('common.paid') : t('common.refunded')}
                </Badge>
              ),
            },
            {
              key: 'no',
              header: t('billingAdmin.orderAndTime'),
              mobile: 'full',
              cell: (o) => (
                <div className="space-y-0.5">
                  <div className="inline-flex items-center gap-1 font-mono text-xs break-all text-fg-2">
                    {o.no}
                    <CopyButton value={o.no} />
                  </div>
                  <div className="tabular text-xs whitespace-nowrap text-fg-3">{formatDate(o.createdAt, 'YYYY-MM-DD HH:mm:ss')}</div>
                </div>
              ),
            },
          ]}
        />
      )}
      {list.data && <Pagination page={page} pageSize={20} total={list.data.total} onChange={setPage} />}
    </>
  );
}

const GATEWAYS: readonly PaymentGateway[] = ['epay', 'stripe', 'heleket'];

/** 管理端在线支付订单查询与手动补单 */
export function AdminPayments() {
  const { t, L } = useI18n();
  const qc = useQueryClient();
  const confirm = useConfirm();
  const currency = useCurrency();
  const [status, setStatus] = useState<PaymentStatus | 'all'>('all');
  const [gateway, setGateway] = useState<PaymentGateway | 'all'>('all');
  const [search, setSearch] = useState('');
  const q = useDeferredValue(search.trim());
  const [page, setPage] = useState(1);

  const list = useQuery({
    queryKey: ['admin-payments', status, gateway, q, page],
    queryFn: () =>
      api.get<AdminPaymentsDTO>('/admin/payments', {
        status: status === 'all' ? undefined : status,
        gateway: gateway === 'all' ? undefined : gateway,
        q: q || undefined,
        page,
        pageSize: 20,
      }),
    placeholderData: keepPreviousData,
  });

  const complete = useMutation({
    mutationFn: (id: number) => api.post<PaymentDTO>(`/admin/payments/${id}/complete`),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin-payments'] });
      void qc.invalidateQueries({ queryKey: ['admin-billing-records'] });
      void qc.invalidateQueries({ queryKey: ['admin-billing-overview'] });
      toast.success(t('billingAdmin.markedPaid'));
    },
    onError: (e) => toast.error(errorText(e)),
  });

  const canReset = !!(search || status !== 'all' || gateway !== 'all');
  const reset = () => {
    setSearch('');
    setStatus('all');
    setGateway('all');
    setPage(1);
  };
  const m = (value?: string) => (value === undefined ? '—' : formatMoney(value, currency));

  return (
    <>
      {!list.error && (
        <BillingMetrics
          busy={list.isFetching}
          className="border-b border-line"
          items={[
            { label: t('billingAdmin.payPaidTotal'), value: m(list.data?.paidAmount), hint: t('billingAdmin.payPaidHint', { n: list.data?.paidCount ?? 0 }) },
            { label: t('billingAdmin.payFeeTotal'), value: m(list.data?.feeAmount), hint: t('billingAdmin.payFeeHint') },
            { label: t('billingAdmin.payPendingTotal'), value: m(list.data?.pendingAmount), hint: t('billingAdmin.payPendingHint', { n: list.data?.pendingCount ?? 0 }) },
            { label: t('billingAdmin.matchingRecords'), value: list.data?.total ?? '—', hint: t('billingAdmin.filteredTotals') },
          ]}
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
        <Select<PaymentStatus | 'all'>
          aria-label={t('common.status')}
          className="sm:w-40"
          value={status}
          onChange={(next) => {
            setStatus(next);
            setPage(1);
          }}
          options={[
            { value: 'all', label: t('billing.allPaymentStatuses'), description: t('billing.payStatusDesc.ALL') },
            ...PAYMENT_STATUSES.map((s) => ({
              value: s,
              label: L.paymentStatus[s],
              description: t(`billing.payStatusDesc.${s}`),
            })),
          ]}
        />
        <Select<PaymentGateway | 'all'>
          aria-label={t('billing.method')}
          className="sm:w-40"
          value={gateway}
          onChange={(next) => {
            setGateway(next);
            setPage(1);
          }}
          options={[
            { value: 'all', label: t('billingAdmin.allGateways'), description: t('billingAdmin.allGatewaysDesc') },
            ...GATEWAYS.map((g) => ({
              value: g,
              label: t(`payAdmin.type.${g}`),
              description: t(`billingAdmin.gatewayDesc.${g}`),
            })),
          ]}
        />
        <div className="relative min-w-0 sm:w-80">
          <Search className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-fg-3" />
          <Input
            aria-label={t('billingAdmin.paySearch')}
            className="pl-9"
            placeholder={t('billingAdmin.paySearch')}
            value={search}
            maxLength={100}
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
        <DataTable<PaymentDTO>
          rows={list.data?.items}
          loading={list.isLoading}
          refreshing={list.isFetching}
          rowKey={(p) => p.id}
          empty={<Empty title={t('billing.noPayments')} action={canReset ? <Button size="sm" onClick={reset}>{t('common.reset')}</Button> : undefined} />}
          columns={[
            {
              key: 'no',
              header: t('billing.paymentNo'),
              mobile: 'title',
              className: 'min-w-44',
              cell: (p) => (
                <div className="space-y-0.5">
                  <div className="inline-flex items-center gap-1 font-mono text-xs font-medium text-fg">
                    {p.no}
                    <CopyButton value={p.no} />
                  </div>
                  {p.externalId && (
                    <div className="inline-flex max-w-[14rem] items-center gap-1 font-mono text-[11px] text-fg-3">
                      <span className="truncate" title={p.externalId}>
                        {t('billingAdmin.externalId')}: {p.externalId}
                      </span>
                      <CopyButton value={p.externalId} />
                    </div>
                  )}
                </div>
              ),
            },
            {
              key: 'user',
              header: t('common.user'),
              cell: (p) =>
                p.user ? (
                  <Link to={`/admin/users/${p.user.id}`} className="font-medium text-fg-2 hover:text-fg hover:underline">
                    {p.user.username}
                  </Link>
                ) : (
                  <span className="text-fg-4">—</span>
                ),
            },
            {
              key: 'channel',
              header: t('billingAdmin.paymentDetail'),
              cell: (p) => (
                <div className="space-y-0.5 text-xs">
                  <div className="font-medium text-fg">{p.channelName ?? t(`payAdmin.type.${p.gateway}`)}</div>
                  <div className="text-fg-3">{p.methodName}</div>
                </div>
              ),
            },
            {
              key: 'paid',
              header: numericHeader(t('billingAdmin.paymentPaid')),
              cell: (p) => (
                <div className="space-y-0.5 md:text-right">
                  <div className="tabular font-medium whitespace-nowrap text-fg">
                    {p.payAmount} {p.currency.toUpperCase()}
                  </div>
                  <div className="tabular text-xs whitespace-nowrap text-fg-3">
                    {t('billingAdmin.fee')} {m(p.fee)}
                  </div>
                </div>
              ),
            },
            {
              key: 'credited',
              header: numericHeader(t('billingAdmin.credited')),
              cell: (p) => <span className="tabular block font-semibold whitespace-nowrap text-fg md:text-right">{m(p.amount)}</span>,
            },
            {
              key: 'status',
              header: t('common.status'),
              cell: (p) => <PaymentStatusBadge status={p.status} />,
            },
            {
              key: 'time',
              header: t('common.time'),
              cell: (p) => (
                <div className="tabular text-xs whitespace-nowrap text-fg-3">
                  <div>{formatDate(p.createdAt, 'YYYY-MM-DD HH:mm:ss')}</div>
                  {p.paidAt && <div className="text-success-text">{t('common.paid')} {formatDate(p.paidAt, 'MM-DD HH:mm:ss')}</div>}
                </div>
              ),
            },
            {
              key: 'actions',
              header: t('common.actions'),
              headerClassName: 'text-right',
              className: 'text-right',
              cell: (p) =>
                p.status !== 'PAID' ? (
                  <Button
                    size="sm"
                    icon={<Check />}
                    loading={complete.isPending && complete.variables === p.id}
                    onClick={async () => {
                      const ok = await confirm({
                        title: t('billingAdmin.markPaidTitle', { no: p.no }),
                        description: t('billingAdmin.markPaidDesc', { user: p.user?.username ?? `#${p.id}`, amount: m(p.amount) }),
                        confirmText: t('billingAdmin.markPaid'),
                      });
                      if (ok) complete.mutate(p.id);
                    }}
                  >
                    {t('billingAdmin.markPaid')}
                  </Button>
                ) : (
                  <span className="text-xs text-fg-4">—</span>
                ),
            },
          ]}
        />
      )}
      {list.data && <Pagination page={page} pageSize={20} total={list.data.total} onChange={setPage} />}
    </>
  );
}
