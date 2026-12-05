import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ReceiptText, Search, X } from 'lucide-react';
import { useDeferredValue, useState } from 'react';
import { Link, useNavigate, useSearchParams } from 'react-router';
import { INVOICE_STATUSES, INVOICE_TYPES, type AdminInvoiceDTO, type InvoiceStatus, type InvoiceType } from '@/shared/index';
import { invoiceStatusLabel, invoiceStatusTone, invoiceTypeLabel } from '@/components/billing/InvoiceView';
import { Button, LinkButton } from '@/components/ui/button';
import { useConfirm } from '@/components/ui/confirm';
import { Input } from '@/components/ui/input';
import { Badge, CopyButton, Empty, ErrorState } from '@/components/ui/misc';
import { Select } from '@/components/ui/select';
import { DataTable, Pagination } from '@/components/ui/table';
import { TabBar } from '@/components/ui/tabs';
import { useI18n } from '@/i18n';
import { api, errorText } from '@/lib/api';
import { dayjs, formatDate, formatMoney } from '@/lib/format';
import { adminInvoiceListOptions, type InvoiceFilters } from '@/lib/invoice-query';
import { useCurrency } from '@/lib/queries';
import { toast } from '@/lib/toast';
import { BillingMetrics, DiscountCell, numericHeader } from './billing-ui';

const QUICK_STATUSES: Array<InvoiceStatus | 'ALL'> = ['ALL', 'PENDING', 'PAID', 'CANCELED', 'EXPIRED'];

export function Invoices() {
  const { t, L } = useI18n();
  const qc = useQueryClient();
  const confirm = useConfirm();
  const currency = useCurrency();
  const navigate = useNavigate();
  const [params, setParams] = useSearchParams();

  const statusParam = params.get('status') as InvoiceStatus;
  const typeParam = params.get('type') as InvoiceType;
  const dateParam = (key: string) => {
    const value = params.get(key) ?? '';
    return /^\d{4}-\d{2}-\d{2}$/.test(value) && dayjs(value).isValid() && dayjs(value).format('YYYY-MM-DD') === value ? value : '';
  };

  const [search, setSearch] = useState(() => (params.get('q') ?? '').slice(0, 100));
  const deferredQ = useDeferredValue(search.trim());
  const status: InvoiceStatus | 'ALL' = INVOICE_STATUSES.includes(statusParam) ? statusParam : 'ALL';
  const type: InvoiceType | 'ALL' = INVOICE_TYPES.includes(typeParam) ? typeParam : 'ALL';
  const startDate = dateParam('startDate');
  const endDate = dateParam('endDate');
  const page = Math.max(1, Math.min(1_000_000, Math.floor(Number(params.get('page'))) || 1));

  const filters: InvoiceFilters = { q: deferredQ, status, type, startDate, endDate };
  const list = useQuery({ ...adminInvoiceListOptions(filters, page), placeholderData: keepPreviousData });

  const cancelMutation = useMutation({
    mutationFn: (id: number) => api.post<AdminInvoiceDTO>(`/admin/billing/invoices/${id}/cancel`),
    onSuccess: (data) => {
      qc.setQueryData(['admin-invoice', data.id], data);
      void qc.invalidateQueries({ queryKey: ['admin-invoices'] });
      void qc.invalidateQueries({ queryKey: ['admin-billing-overview'] });
      toast.success(t('billingAdmin.adminCanceled'));
    },
    onError: (e) => toast.error(errorText(e)),
  });

  const updateParam = (patch: Record<string, string | null>) => {
    const p = new URLSearchParams(params);
    p.set('tab', 'invoices');
    p.delete('view');
    for (const [k, v] of Object.entries(patch)) {
      if (v && v !== 'ALL') p.set(k, v);
      else p.delete(k);
    }
    if (!('page' in patch)) p.delete('page');
    setParams(p, { replace: true });
  };

  const filtered = !!(deferredQ || status !== 'ALL' || type !== 'ALL' || startDate || endDate);
  const canReset = filtered || !!search;
  const reset = () => {
    setSearch('');
    const p = new URLSearchParams();
    p.set('tab', 'invoices');
    setParams(p, { replace: true });
  };

  const detailUrl = (id: number) => {
    const p = new URLSearchParams(params);
    if (deferredQ) p.set('q', deferredQ);
    else p.delete('q');
    return `/admin/billing/invoices/${id}?${p}`;
  };
  const m = (value?: string) => (value === undefined ? '—' : formatMoney(value, currency));

  return (
    <>
      {!list.isError && (
        <BillingMetrics
          busy={list.isFetching}
          className="border-b border-line"
          items={[
            { label: t('billingAdmin.pendingAmount'), value: m(list.data?.pending.amount), hint: t('billingAdmin.pendingHint', { n: list.data?.pending.count ?? 0 }) },
            { label: t('billingAdmin.paidInvoices'), value: m(list.data?.paid.amount), hint: t('billingAdmin.paidInvoiceHint', { n: list.data?.paid.count ?? 0 }) },
            { label: t('billingAdmin.nightDiscount'), value: m(list.data?.discounts.nightMarket), hint: t('billingAdmin.paidDiscountScope') },
            {
              label: t('billingAdmin.totalDiscount'),
              value: m(list.data?.discounts.total),
              hint: (
                <>
                  {t('billingAdmin.couponDiscount')} {m(list.data?.discounts.coupon)}
                  {Number(list.data?.discounts.other) > 0 ? ` · ${t('billingAdmin.otherDiscount')} ${m(list.data?.discounts.other)}` : ''}
                </>
              ),
            },
          ]}
        />
      )}

      <div className="border-b border-line px-4 pt-2.5 sm:px-5">
        <TabBar<InvoiceStatus | 'ALL'>
          value={status === 'PROCESSING' ? 'ALL' : status}
          onChange={(next) => updateParam({ status: next })}
          className="border-b-0"
          items={QUICK_STATUSES.map((s) => ({
            value: s,
            label: s === 'ALL' ? t('billingAdmin.allStatuses') : t(invoiceStatusLabel[s]),
            ...(s === 'PENDING' && list.data?.pending.count ? { count: list.data.pending.count } : {}),
          }))}
        />
      </div>

      <div className="border-b border-line bg-surface-2/30 px-4 py-3 sm:px-5">
        <div className="grid grid-cols-2 items-center gap-2.5 xl:flex xl:flex-wrap">
          <div className="relative col-span-2 min-w-0 xl:min-w-64 xl:flex-1">
            <Search className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-fg-3" />
            <Input
              aria-label={t('billingAdmin.invoiceSearch')}
              placeholder={t('billingAdmin.invoiceSearch')}
              maxLength={100}
              className="pl-9"
              value={search}
              onChange={(event) => {
                setSearch(event.target.value);
                if (page !== 1) updateParam({ page: null });
              }}
            />
          </div>
          <Select<InvoiceStatus | 'ALL'>
            aria-label={t('invoice.paymentStatus')}
            className="xl:w-40"
            value={status}
            onChange={(next) => updateParam({ status: next })}
            options={[
              { value: 'ALL', label: t('billingAdmin.allStatuses'), description: t('invoice.statusDesc.ALL') },
              ...INVOICE_STATUSES.map((value) => ({
                value,
                label: t(invoiceStatusLabel[value]),
                description: t(`invoice.statusDesc.${value}`),
              })),
            ]}
          />
          <Select<InvoiceType | 'ALL'>
            aria-label={t('invoice.allTypes')}
            className="xl:w-40"
            value={type}
            onChange={(next) => updateParam({ type: next })}
            options={[
              { value: 'ALL', label: t('invoice.allTypes'), description: t('invoice.typeDesc.ALL') },
              ...INVOICE_TYPES.map((value) => ({
                value,
                label: t(invoiceTypeLabel[value]),
                description: t(`invoice.typeDesc.${value}`),
              })),
            ]}
          />
          <Input
            type="date"
            aria-label={t('invoice.startDate')}
            title={t('invoice.startDate')}
            className="xl:w-38"
            value={startDate}
            max={endDate || undefined}
            onChange={(event) => updateParam({ startDate: event.target.value })}
          />
          <Input
            type="date"
            aria-label={t('invoice.endDate')}
            title={t('invoice.endDate')}
            className="xl:w-38"
            value={endDate}
            min={startDate || undefined}
            onChange={(event) => updateParam({ endDate: event.target.value })}
          />
          {canReset && (
            <Button variant="ghost" onClick={reset} className="col-span-2 xl:w-auto">
              {t('common.reset')}
            </Button>
          )}
          <span aria-live="polite" className="col-span-2 text-xs text-fg-3 xl:ml-auto xl:w-auto">
            {list.data ? t('invoice.count', { n: list.data.total }) : t('common.loading')}
          </span>
        </div>
      </div>

      {list.isError ? (
        <ErrorState error={list.error} onRetry={() => void list.refetch()} />
      ) : (
        <DataTable
          rows={list.data?.items}
          rowKey={(invoice) => invoice.id}
          loading={list.isLoading}
          refreshing={list.isFetching}
          onRowClick={(invoice) => navigate(detailUrl(invoice.id))}
          empty={<Empty icon={<ReceiptText />} title={t('invoice.noResults')} action={canReset ? <Button size="sm" onClick={reset}>{t('common.reset')}</Button> : undefined} />}
          columns={[
            {
              key: 'name',
              header: t('billingAdmin.orderProduct'),
              mobile: 'title',
              className: 'min-w-52',
              cell: (invoice) => {
                const config = invoice.purchaseConfig;
                const title = config
                  ? `${config.product} / ${config.plan}`
                  : invoice.plan
                    ? `${invoice.plan.product} / ${invoice.plan.name}`
                    : invoice.description;
                const hostname = config?.hostname ?? invoice.instance?.hostname;
                const cycle = config?.cycle ?? invoice.cycle;
                const cycleText = cycle
                  ? invoice.type === 'RENEW' && invoice.periods
                    ? t('invoice.renewPeriods', { cycle: L.billingCycle[cycle], n: invoice.periods })
                    : L.billingCycle[cycle]
                  : null;
                return (
                  <div className="max-w-sm space-y-0.5">
                    <Link to={detailUrl(invoice.id)} onClick={(e) => e.stopPropagation()} className="font-medium text-fg hover:underline">
                      {title}
                    </Link>
                    <div className="text-xs text-fg-3">{[t(invoiceTypeLabel[invoice.type]), hostname, cycleText].filter(Boolean).join(' · ')}</div>
                    <div className="inline-flex items-center gap-1 font-mono text-xs text-fg-3" onClick={(e) => e.stopPropagation()}>
                      <span className="break-all">{invoice.no}</span>
                      <CopyButton value={invoice.no} />
                    </div>
                  </div>
                );
              },
            },
            {
              key: 'user',
              header: t('common.user'),
              cell: (invoice) => (
                <div className="leading-tight" onClick={(e) => e.stopPropagation()}>
                  <Link className="font-medium text-fg-2 hover:text-fg hover:underline" to={`/admin/users/${invoice.user.id}`}>
                    {invoice.user.username}
                  </Link>
                  <div className="max-w-[11rem] truncate text-xs text-fg-3" title={invoice.user.email}>
                    {invoice.user.email}
                  </div>
                </div>
              ),
            },
            {
              key: 'original',
              header: numericHeader(t('billingAdmin.originalAmount')),
              mobile: 'hide',
              cell: (invoice) => (
                <span className="tabular block whitespace-nowrap text-fg-3 md:text-right">
                  {formatMoney(Number(invoice.amount) + Number(invoice.discount), currency)}
                </span>
              ),
            },
            {
              key: 'discount',
              header: numericHeader(t('billingAdmin.discountAmount')),
              cell: (invoice) => <DiscountCell discount={invoice.discount} source={invoice.discountSource} code={invoice.couponCode} currency={currency} />,
            },
            {
              key: 'amount',
              header: numericHeader(t('invoice.amount')),
              cell: (invoice) => <span className="tabular block font-semibold whitespace-nowrap text-fg md:text-right">{m(invoice.amount)}</span>,
            },
            {
              key: 'status',
              header: t('invoice.paymentStatus'),
              cell: (invoice) => (
                <div className="space-y-1">
                  <Badge dot pulse={invoice.status === 'PROCESSING'} tone={invoiceStatusTone[invoice.status]}>
                    {t(invoiceStatusLabel[invoice.status])}
                  </Badge>
                  {invoice.status === 'PENDING' && invoice.expiresAt && (
                    <div className="tabular text-[11px] whitespace-nowrap text-fg-3">
                      {t('invoice.expires')} {formatDate(invoice.expiresAt, 'MM-DD HH:mm')}
                    </div>
                  )}
                </div>
              ),
            },
            {
              key: 'created',
              header: t('invoice.createdAt'),
              cell: (invoice) => (
                <time className="tabular text-xs whitespace-nowrap text-fg-3" dateTime={invoice.createdAt}>
                  {formatDate(invoice.createdAt, 'YYYY-MM-DD')}
                  <br />
                  {formatDate(invoice.createdAt, 'HH:mm:ss')}
                </time>
              ),
            },
            {
              key: 'actions',
              header: t('common.actions'),
              headerClassName: 'text-right',
              className: 'text-right',
              cell: (invoice) => (
                <div className="inline-flex items-center justify-end gap-1.5" onClick={(e) => e.stopPropagation()}>
                  {invoice.status === 'PENDING' && (
                    <Button
                      size="icon-sm"
                      variant="danger-ghost"
                      title={t('billingAdmin.adminCancel')}
                      aria-label={t('billingAdmin.adminCancel')}
                      loading={cancelMutation.isPending && cancelMutation.variables === invoice.id}
                      onClick={async () => {
                        const ok = await confirm({
                          title: t('billingAdmin.adminCancelTitle', { no: invoice.no }),
                          description: t('billingAdmin.adminCancelDesc'),
                          confirmText: t('billingAdmin.adminCancel'),
                          danger: true,
                        });
                        if (ok) cancelMutation.mutate(invoice.id);
                      }}
                    >
                      <X />
                    </Button>
                  )}
                  <LinkButton size="sm" to={detailUrl(invoice.id)}>
                    {t('invoice.viewDetails')}
                  </LinkButton>
                </div>
              ),
            },
          ]}
        />
      )}
      {list.data && !list.isError && (
        <Pagination
          page={page}
          pageSize={20}
          total={list.data.total}
          onChange={(next) => updateParam({ page: next > 1 ? String(next) : null })}
        />
      )}
    </>
  );
}
