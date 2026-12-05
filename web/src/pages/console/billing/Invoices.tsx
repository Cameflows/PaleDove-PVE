import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { CheckCircle2, Clock, ReceiptText, Search, Wallet } from 'lucide-react';
import { useDeferredValue, useState } from 'react';
import { Link, useNavigate, useSearchParams } from 'react-router';
import { INVOICE_STATUSES, INVOICE_TYPES, type InvoiceDTO, type InvoiceStatus, type InvoiceType } from '../../../shared/index';
import { invoiceStatusLabel, invoiceStatusTone, invoiceTypeLabel } from '@/components/billing/InvoiceView';
import { PageHeader } from '@/components/page';
import { Button, LinkButton } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Badge, Card, Empty, ErrorState } from '@/components/ui/misc';
import { Select } from '@/components/ui/select';
import { DataTable, Pagination } from '@/components/ui/table';
import { TabBar } from '@/components/ui/tabs';
import { useI18n } from '@/i18n';
import { dayjs, formatDate, formatMoney } from '@/lib/format';
import { invoiceListOptions, type InvoiceFilters } from '@/lib/invoice-query';
import { useCurrency, useMe } from '@/lib/queries';
import { Stat, StatStrip } from '@/pages/admin/catalog/product-ui';

const QUICK_STATUSES: Array<InvoiceStatus | 'ALL'> = ['ALL', 'PENDING', 'PAID', 'CANCELED', 'EXPIRED'];

function InvoiceTime({ value }: { value: string }) {
  return (
    <time dateTime={value} className="tabular block whitespace-nowrap text-[13px] leading-5 text-fg-2">
      <span className="block">{formatDate(value, 'YYYY-MM-DD')}</span>
      <span className="block text-xs text-fg-3">{formatDate(value, 'HH:mm:ss')}</span>
    </time>
  );
}

export default function Invoices() {
  const { t, L } = useI18n();
  const currency = useCurrency();
  const { data: me } = useMe();
  const navigate = useNavigate();
  const [params, setParams] = useSearchParams();

  const statusParam = params.get('status') as InvoiceStatus;
  const typeParam = params.get('type') as InvoiceType;
  const validDate = (key: string) => {
    const v = params.get(key) ?? '';
    return /^\d{4}-\d{2}-\d{2}$/.test(v) && dayjs(v).isValid() && dayjs(v).format('YYYY-MM-DD') === v ? v : '';
  };

  const [search, setSearch] = useState(() => (params.get('q') ?? '').slice(0, 100));
  const deferredQ = useDeferredValue(search.trim());
  const status: InvoiceStatus | 'ALL' = INVOICE_STATUSES.includes(statusParam) ? statusParam : 'ALL';
  const type: InvoiceType | 'ALL' = INVOICE_TYPES.includes(typeParam) ? typeParam : 'ALL';
  const startDate = validDate('startDate');
  const endDate = validDate('endDate');
  const page = Math.max(1, Math.min(1_000_000, Math.floor(Number(params.get('page'))) || 1));
  const [pageSize, setPageSize] = useState(20);

  const filters: InvoiceFilters = { q: deferredQ, status, type, startDate, endDate };
  const query = useQuery({
    ...invoiceListOptions(filters, page, pageSize),
    placeholderData: keepPreviousData,
  });

  const updateParam = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [k, v] of Object.entries(patch)) {
      if (v && v !== 'ALL') next.set(k, v);
      else next.delete(k);
    }
    if (!('page' in patch)) next.delete('page');
    setParams(next, { replace: true });
  };

  const filtered = !!(deferredQ || status !== 'ALL' || type !== 'ALL' || startDate || endDate);
  const canReset = filtered || !!search;
  const reset = () => {
    setSearch('');
    setParams(new URLSearchParams(), { replace: true });
  };

  const summary = query.data?.summary;
  const money = (v: number | string) => formatMoney(v, currency);

  return (
    <div className="space-y-4">
      <PageHeader
        title={t('invoice.title')}
        description={t('invoice.subtitle')}
        actions={
          <LinkButton to="/console/billing" icon={<Wallet />}>
            {t('nav.billing')}
          </LinkButton>
        }
      />

      <StatStrip>
        <Stat
          icon={<Clock />}
          label={t('invoice.pendingSummary')}
          value={summary ? money(summary.pendingAmount) : '—'}
          hint={t('invoice.pendingSummaryHint', { n: summary?.pendingCount ?? 0 })}
        />
        <Stat
          icon={<CheckCircle2 />}
          label={t('invoice.paidSummary')}
          value={summary ? money(summary.paidAmount) : '—'}
          hint={t('invoice.paidSummaryHint', { n: summary?.paidCount ?? 0 })}
        />
        <Stat
          icon={<Wallet />}
          label={t('shell.balance')}
          value={money(me?.balance ?? 0)}
          hint={
            <Link to="/console/billing?topup=1" className="text-fg-2 underline decoration-line-strong underline-offset-4 hover:text-fg">
              {t('shell.topUp')}
            </Link>
          }
        />
        <Stat
          icon={<ReceiptText />}
          label={t('billingAdmin.matchingRecords')}
          value={query.data ? query.data.total : '—'}
          hint={filtered ? t('billingAdmin.filteredTotals') : t('invoice.allStatuses')}
        />
      </StatStrip>

      <Card className="overflow-hidden">
        <div className="border-b border-line px-4 pt-2.5 sm:px-5">
          <TabBar<InvoiceStatus | 'ALL'>
            value={status === 'PROCESSING' ? 'ALL' : status}
            onChange={(next) => updateParam({ status: next })}
            className="border-b-0"
            items={QUICK_STATUSES.map((s) => ({
              value: s,
              label: s === 'ALL' ? t('invoice.allStatuses') : t(invoiceStatusLabel[s]),
              ...(s === 'PENDING' && summary?.pendingCount ? { count: summary.pendingCount } : {}),
            }))}
          />
        </div>

        <div className="border-b border-line bg-surface-2/30 px-4 py-3 sm:px-5">
          <div className="grid grid-cols-2 items-center gap-2.5 xl:flex xl:flex-wrap">
            <div className="relative col-span-2 min-w-0 xl:min-w-64 xl:flex-1">
              <Search aria-hidden className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-fg-3" />
              <Input
                aria-label={t('invoice.searchSmart')}
                placeholder={t('invoice.searchSmart')}
                value={search}
                maxLength={100}
                onChange={(e) => {
                  setSearch(e.target.value);
                  if (page !== 1) updateParam({ page: null });
                }}
                className="pl-9"
              />
            </div>
            <Select<InvoiceStatus | 'ALL'>
              aria-label={t('invoice.paymentStatus')}
              value={status}
              onChange={(next) => updateParam({ status: next })}
              options={[
                { value: 'ALL', label: t('invoice.allStatuses'), description: t('invoice.statusDesc.ALL') },
                ...INVOICE_STATUSES.map((s) => ({
                  value: s,
                  label: t(invoiceStatusLabel[s]),
                  description: t(`invoice.statusDesc.${s}`),
                })),
              ]}
              className="xl:w-40 xl:shrink-0"
            />
            <Select<InvoiceType | 'ALL'>
              aria-label={t('invoice.allTypes')}
              value={type}
              onChange={(next) => updateParam({ type: next })}
              options={[
                { value: 'ALL', label: t('invoice.allTypes'), description: t('invoice.typeDesc.ALL') },
                ...INVOICE_TYPES.map((ty) => ({
                  value: ty,
                  label: t(invoiceTypeLabel[ty]),
                  description: t(`invoice.typeDesc.${ty}`),
                })),
              ]}
              className="xl:w-40 xl:shrink-0"
            />
            <Input
              type="date"
              aria-label={t('invoice.startDate')}
              title={t('invoice.startDate')}
              value={startDate}
              max={endDate || undefined}
              onChange={(e) => updateParam({ startDate: e.target.value })}
              className="xl:w-38 xl:shrink-0"
            />
            <Input
              type="date"
              aria-label={t('invoice.endDate')}
              title={t('invoice.endDate')}
              value={endDate}
              min={startDate || undefined}
              onChange={(e) => updateParam({ endDate: e.target.value })}
              className="xl:w-38 xl:shrink-0"
            />
            {canReset && (
              <Button variant="ghost" onClick={reset} className="col-span-2 xl:w-auto">
                {t('common.reset')}
              </Button>
            )}
          </div>
        </div>

        {query.isError ? (
          <ErrorState error={query.error} onRetry={() => void query.refetch()} />
        ) : (
          <DataTable<InvoiceDTO>
            rows={query.data?.items}
            rowKey={(invoice) => invoice.id}
            loading={query.isLoading}
            refreshing={query.isFetching}
            onRowClick={(invoice) => navigate(`/console/invoices/${invoice.id}`)}
            empty={
              <Empty
                icon={<ReceiptText />}
                title={t(filtered ? 'invoice.noResults' : 'invoice.empty')}
                action={filtered ? <Button size="sm" onClick={reset}>{t('common.reset')}</Button> : undefined}
              />
            }
            columns={[
              {
                key: 'name',
                header: t('invoice.name'),
                mobile: 'title',
                className: 'min-w-52',
                cell: (invoice) => {
                  const config = invoice.purchaseConfig;
                  const title = config
                    ? `${config.product} / ${config.plan}`
                    : invoice.plan
                      ? `${invoice.plan.product} / ${invoice.plan.name}`
                      : (invoice.instance?.hostname ?? invoice.description);
                  const hostname = config?.hostname ?? invoice.instance?.hostname;
                  const cycle = config?.cycle ?? invoice.cycle;
                  const cyclePart = cycle
                    ? invoice.type === 'RENEW' && invoice.periods
                      ? t('invoice.renewPeriods', { cycle: L.billingCycle[cycle], n: invoice.periods })
                      : L.billingCycle[cycle]
                    : null;
                  return (
                    <div className="max-w-md space-y-0.5">
                      <div className="font-medium leading-5 break-words text-fg">{title}</div>
                      <div className="text-xs leading-5 text-fg-3">
                        {[t(invoiceTypeLabel[invoice.type]), hostname, cyclePart].filter(Boolean).join(' · ')}
                      </div>
                      <div className="font-mono text-xs text-fg-3">{invoice.no}</div>
                    </div>
                  );
                },
              },
              {
                key: 'amount',
                header: t('invoice.amount'),
                className: 'text-right',
                headerClassName: 'text-right',
                cell: (invoice) => (
                  <div className="tabular whitespace-nowrap">
                    <div className="font-semibold text-fg">{money(invoice.amount)}</div>
                    {Number(invoice.discount) > 0 && (
                      <div className="mt-0.5 text-[11px] text-success-text">
                        {t(
                          invoice.discountSource === 'NIGHT_MARKET'
                            ? 'billingAdmin.nightDiscount'
                            : invoice.discountSource === 'COUPON'
                              ? 'billingAdmin.couponDiscount'
                              : 'billingAdmin.otherDiscount',
                        )}{' '}
                        −{money(invoice.discount)}
                      </div>
                    )}
                  </div>
                ),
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
              { key: 'createdAt', header: t('invoice.createdAt'), cell: (invoice) => <InvoiceTime value={invoice.createdAt} /> },
              {
                key: 'paidAt',
                header: t('invoice.paidAt'),
                mobile: 'hide',
                cell: (invoice) => (invoice.paidAt ? <InvoiceTime value={invoice.paidAt} /> : <span className="text-xs text-fg-4">—</span>),
              },
              {
                key: 'actions',
                header: t('common.actions'),
                headerClassName: 'text-right',
                className: 'text-right',
                cell: (invoice) => (
                  <LinkButton
                    size="sm"
                    variant={invoice.status === 'PENDING' ? 'primary' : undefined}
                    to={`/console/invoices/${invoice.id}`}
                    onClick={(e) => e.stopPropagation()}
                  >
                    {t(invoice.status === 'PENDING' ? 'invoice.goPay' : 'invoice.viewDetails')}
                  </LinkButton>
                ),
              },
            ]}
          />
        )}
        {query.data && !query.isError && (
          <Pagination
            page={page}
            pageSize={pageSize}
            total={query.data.total}
            onChange={(next) => updateParam({ page: next > 1 ? String(next) : null })}
            onPageSizeChange={(size) => {
              setPageSize(size);
              updateParam({ page: null });
            }}
            pageSizes={[20, 50, 100]}
          />
        )}
      </Card>
    </div>
  );
}
