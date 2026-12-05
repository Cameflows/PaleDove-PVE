import { Popover } from '@base-ui/react/popover';
import { ArrowUpRight, Sparkles } from 'lucide-react';
import { Link } from 'react-router';
import type { CSSProperties, ReactNode } from 'react';
import { isNatType, type InvoiceDTO, type InvoicePurchaseConfigDTO, type InvoiceStatus, type InvoiceType } from '@/shared/index';
import { PageHeader } from '@/components/page';
import { Alert, Badge, Card, CardBody, CardHeader, CopyButton, Skeleton, Tag, type Tone } from '@/components/ui/misc';
import { useI18n } from '@/i18n';
import { cn } from '@/lib/cn';
import { formatBandwidth, formatCores, formatDate, formatMemory, formatMoney, formatTraffic } from '@/lib/format';
import { diskIoText } from '@/lib/plans';
import { useCurrency } from '@/lib/queries';

export const invoiceStatusTone: Record<InvoiceStatus, Tone> = {
  PENDING: 'warning',
  PROCESSING: 'warning',
  PAID: 'success',
  CANCELED: 'neutral',
  EXPIRED: 'danger',
};

export const invoiceStatusLabel = {
  PENDING: 'invoice.pending',
  PROCESSING: 'invoice.processing',
  PAID: 'invoice.paid',
  CANCELED: 'invoice.canceled',
  EXPIRED: 'invoice.expired',
} as const;

export const invoiceTypeLabel = {
  PURCHASE: 'invoice.purchase',
  RENEW: 'invoice.renew',
  TRAFFIC_RESET: 'invoice.trafficReset',
} as const;

function PurchaseConfiguration({ config }: { config: InvoicePurchaseConfigDTO }) {
  const { t, L } = useI18n();
  const traffic = formatTraffic(config.traffic);
  const trafficValue = `${traffic} · ${L.trafficMode[config.trafficMode]}`;
  const network = [
    isNatType(config.type) ? t('store.natPorts', { n: config.portLimit }) : t('store.ipv4One'),
    config.ipv6Count > 0 ? t('store.ipv6N', { n: config.ipv6Count }) : null,
  ]
    .filter(Boolean)
    .join(' · ');
  const cpuText = config.cpuAllowance ? `${formatCores(config.cpu)} (${config.cpuAllowance}%)` : formatCores(config.cpu);
  const fields: { label: string; value: ReactNode; mono?: boolean }[] = [
    { label: t('store.hostname'), value: config.hostname, mono: true },
    { label: t('common.region'), value: config.region },
    ...(config.node ? [{ label: t('invoice.node'), value: config.node }] : []),
    { label: t('common.type'), value: L.instanceType[config.type] },
    { label: t('store.os'), value: config.image ?? '—' },
    { label: t('store.cycle'), value: L.billingCycle[config.cycle] },
    { label: 'CPU', value: cpuText },
    { label: t('spec.memory'), value: formatMemory(config.memory) },
    ...(config.swap > 0 ? [{ label: 'SWAP', value: t('store.swapValue', { size: formatMemory(config.swap) }) }] : []),
    { label: t('spec.disk'), value: `${config.disk} GB` },
    {
      label: t('spec.traffic'),
      value: config.trafficIsEstimate ? (
        <Popover.Root>
          <Popover.Trigger openOnHover className="cursor-help text-left underline decoration-line-strong decoration-dotted underline-offset-4">
            {trafficValue}
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Positioner sideOffset={6} className="z-[80]">
              <Popover.Popup className="popup-anim max-w-xs rounded-md bg-fg px-2.5 py-1.5 text-xs leading-relaxed text-bg shadow-card">
                <Popover.Description>{t('invoice.trafficEstimate', { traffic })}</Popover.Description>
              </Popover.Popup>
            </Popover.Positioner>
          </Popover.Portal>
        </Popover.Root>
      ) : (
        trafficValue
      ),
    },
    { label: t('overview.ingressLimit'), value: formatBandwidth(config.bandwidthIn) },
    { label: t('overview.egressLimit'), value: formatBandwidth(config.bandwidthOut) },
    { label: t('store.colNetwork'), value: network },
    ...(isNatType(config.type) ? [{ label: t('spec.portsSites'), value: t('spec.portsSitesValue', { ports: config.portLimit, sites: config.siteLimit }) }] : []),
    { label: t('spec.snapshots'), value: String(config.snapshotLimit) },
  ];
  const io = diskIoText(config, t);
  if (io) fields.push({ label: t('spec.diskIo'), value: io });

  return (
    <Card>
      <CardHeader title={t('invoice.configuration')} description={!config.snapshot ? t('invoice.legacyConfiguration') : undefined} />
      <CardBody>
        <dl className="grid grid-cols-2 gap-x-6 gap-y-3.5 sm:grid-cols-3 xl:grid-cols-4">
          {fields.map(({ label, value, mono }) => (
            <div key={label} className="min-w-0">
              <dt className="text-xs text-fg-3">{label}</dt>
              <dd className={mono ? 'mt-1 font-mono text-[13px] font-medium break-all text-fg' : 'mt-1 text-[13px] font-medium break-words text-fg'}>
                {value}
              </dd>
            </div>
          ))}
        </dl>
      </CardBody>
    </Card>
  );
}

export function InvoiceLoading() {
  const { t } = useI18n();
  return (
    <div className="space-y-4" aria-busy="true" aria-label={t('common.loading')}>
      <div className="flex flex-wrap items-center justify-between gap-3 py-1">
        <div className="space-y-2">
          <Skeleton className="h-7 w-56 max-w-full" />
          <Skeleton className="h-4 w-40" />
        </div>
        <Skeleton className="h-7 w-24 rounded-full" />
      </div>
      <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_21.5rem]">
        <div className="space-y-4">
          <Skeleton className="h-12 w-full rounded-lg" />
          <Card className="space-y-4 p-5">
            <Skeleton className="h-5 w-28" />
            <Skeleton className="h-16 w-full" />
          </Card>
          <Card className="space-y-4 p-5">
            <Skeleton className="h-5 w-28" />
            <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
              {[0, 1, 2, 3, 4, 5, 6, 7].map((i) => (
                <div key={i} className="space-y-2">
                  <Skeleton className="h-3 w-16" />
                  <Skeleton className="h-4 w-24" />
                </div>
              ))}
            </div>
          </Card>
        </div>
        <Card className="space-y-4 p-5">
          <Skeleton className="h-5 w-24" />
          <Skeleton className="h-20 w-full" />
          <Skeleton className="h-10 w-full" />
        </Card>
      </div>
    </div>
  );
}

export function InvoiceView({
  invoice,
  actions,
  settlement,
  backTo,
  customer,
  instanceLink,
  reveal = 'none',
}: {
  invoice: InvoiceDTO;
  /** 页头右侧附加按钮（兼容旧调用） */
  actions?: ReactNode;
  /** 右侧结算面板底部的支付 / 代扣 / 充值操作区 */
  settlement?: ReactNode;
  backTo: string;
  customer?: { id: number; username: string; email: string; balance?: string };
  instanceLink?: string;
  /** 从下单过渡幕布交接进入时的入场状态：hold 在幕布下等待首帧绘制，enter 播放分层柔和入场 */
  reveal?: 'none' | 'hold' | 'enter';
}) {
  const { t, L } = useI18n();
  const currency = useCurrency();
  const config = invoice.type === 'PURCHASE' ? invoice.purchaseConfig : null;
  const productPlan = config ? `${config.product} / ${config.plan}` : invoice.plan ? `${invoice.plan.product} / ${invoice.plan.name}` : null;
  const hostname = config?.hostname ?? invoice.instance?.hostname ?? null;
  const instanceType = config?.type ?? invoice.instance?.type ?? null;
  const original = Number(invoice.amount) + Number(invoice.discount);
  const discountNum = Number(invoice.discount);
  const money = (v: number | string) => formatMoney(v, currency);

  const cycleSummary = (() => {
    const cycle = config?.cycle ?? invoice.cycle;
    if (!cycle) return null;
    const cycleName = L.billingCycle[cycle];
    if (invoice.type === 'RENEW' && invoice.periods && invoice.periods > 0) {
      return t('invoice.renewPeriods', { cycle: cycleName, n: invoice.periods });
    }
    return cycleName;
  })();

  const discountLabel =
    invoice.discountSource === 'NIGHT_MARKET'
      ? t('billingAdmin.nightDiscount')
      : invoice.discountSource === 'COUPON'
        ? t('billingAdmin.couponDiscount')
        : t('billingAdmin.otherDiscount');

  const statusBanner = () => {
    if (invoice.status === 'PENDING') {
      return (
        <Alert tone="warning">
          {invoice.expiresAt ? t('invoice.pendingBanner', { time: formatDate(invoice.expiresAt) }) : t('invoice.pendingNoExpiryBanner')}
        </Alert>
      );
    }
    if (invoice.status === 'PROCESSING') return <Alert tone="warning">{t('invoice.processingBanner')}</Alert>;
    if (invoice.status === 'PAID') {
      return (
        <Alert
          tone="success"
          action={
            instanceLink && invoice.instanceId ? (
              <Link to={instanceLink} className="inline-flex items-center gap-1 font-medium text-success-text hover:underline">
                {t('invoice.openInstance')}
                <ArrowUpRight className="size-3.5" />
              </Link>
            ) : undefined
          }
        >
          {t('invoice.paidBanner', { time: formatDate(invoice.paidAt ?? invoice.updatedAt) })}
        </Alert>
      );
    }
    if (invoice.status === 'EXPIRED') return <Alert tone="danger">{t('invoice.expiredBanner')}</Alert>;
    return <Alert tone="neutral">{t('invoice.canceledBanner')}</Alert>;
  };

  const stageStyle = (delayMs: number): CSSProperties | undefined =>
    reveal === 'enter' ? ({ '--reveal-delay': `${delayMs}ms` } as CSSProperties) : undefined;
  const stageClass = reveal === 'enter' ? 'invoice-reveal-item' : undefined;

  return (
    <div className={cn('space-y-4', reveal === 'hold' && 'opacity-0')}>
      <div className={stageClass} style={stageStyle(0)}>
        <PageHeader
          back={{ to: backTo, label: t('invoice.back') }}
          title={
            <span className="inline-flex flex-wrap items-center gap-2">
              <span className="font-mono tracking-tight">{invoice.no}</span>
              <CopyButton value={invoice.no} />
            </span>
          }
          description={`${t(invoiceTypeLabel[invoice.type as InvoiceType])} · ${formatDate(invoice.createdAt)}`}
          actions={
            <>
              <Badge dot pulse={invoice.status === 'PROCESSING'} tone={invoiceStatusTone[invoice.status]}>
                {t(invoiceStatusLabel[invoice.status])}
              </Badge>
              {actions}
            </>
          }
        />
      </div>

      <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_21.5rem] lg:items-start">
        <div className={cn('min-w-0 space-y-4', stageClass)} style={stageStyle(55)}>
          {statusBanner()}

          <Card className="overflow-hidden">
            <CardHeader
              title={t('invoice.detail')}
              actions={
                instanceLink && hostname ? (
                  <Link to={instanceLink} className="inline-flex items-center gap-1 font-mono text-xs text-fg-2 hover:text-fg hover:underline">
                    {hostname}
                    <ArrowUpRight className="size-3.5" />
                  </Link>
                ) : undefined
              }
            />
            <div className="divide-y divide-line">
              <div className="flex flex-col gap-3 px-4 py-4 sm:flex-row sm:items-start sm:justify-between sm:px-5">
                <div className="min-w-0 space-y-1.5">
                  <div className="flex flex-wrap items-center gap-2">
                    <Tag tone="primary">{t(invoiceTypeLabel[invoice.type as InvoiceType])}</Tag>
                    {instanceType && <Tag>{L.instanceType[instanceType]}</Tag>}
                    {cycleSummary && <Tag>{cycleSummary}</Tag>}
                  </div>
                  <div className="text-[15px] font-semibold break-words text-fg">{productPlan ?? hostname ?? invoice.description}</div>
                  <div className="text-xs leading-relaxed break-words text-fg-3">
                    {productPlan && hostname ? (
                      <>
                        <span className="font-mono text-fg-2">{hostname}</span>
                        {invoice.description ? ` · ${invoice.description}` : ''}
                      </>
                    ) : (
                      invoice.description
                    )}
                  </div>
                </div>
                <div className="shrink-0 sm:text-right">
                  <div className="tabular text-base font-semibold text-fg">{money(invoice.amount)}</div>
                  {discountNum > 0 ? (
                    <div className="mt-0.5 tabular text-xs text-fg-3">
                      <span className="line-through">{money(original)}</span>
                      <span className="ml-1.5 text-success-text">−{money(invoice.discount)}</span>
                    </div>
                  ) : (
                    <div className="mt-0.5 text-xs text-fg-3">{t('invoice.quantity')} × {invoice.type === 'RENEW' && invoice.periods ? invoice.periods : 1}</div>
                  )}
                </div>
              </div>

              {invoice.nightMarket && (
                <div className="flex flex-wrap items-center gap-2 bg-surface-2/60 px-4 py-2.5 text-xs text-fg-2 sm:px-5">
                  <Sparkles className="size-3.5 text-fg-3" />
                  <span className="font-medium text-fg">{t('night.title')}</span>
                  <span>·</span>
                  <span>{invoice.nightMarket.name}</span>
                  <Tag>{t(`night.quality.${invoice.nightMarket.quality}`)}</Tag>
                  <span className="text-success-text">{t('night.savePercent', { percent: invoice.nightMarket.discountPercent })}</span>
                  <Tag>{t(`night.mode.${invoice.nightMarket.discountMode ?? 'ONCE'}`)}</Tag>
                </div>
              )}
            </div>
          </Card>

          {config && <PurchaseConfiguration config={config} />}

          <Card>
            <CardHeader title={t('invoice.docInfo')} />
            <CardBody>
              <dl className="grid grid-cols-1 gap-x-6 gap-y-3.5 text-[13px] sm:grid-cols-2">
                <div className="min-w-0">
                  <dt className="text-xs text-fg-3">{t('invoice.number')}</dt>
                  <dd className="mt-1 flex items-center gap-1.5 font-mono text-fg">
                    <span className="break-all">{invoice.no}</span>
                    <CopyButton value={invoice.no} />
                  </dd>
                </div>
                {invoice.orderNo && (
                  <div className="min-w-0">
                    <dt className="text-xs text-fg-3">{t('invoice.linkedOrder')}</dt>
                    <dd className="mt-1 flex items-center gap-1.5 font-mono text-fg">
                      <span className="break-all">{invoice.orderNo}</span>
                      <CopyButton value={invoice.orderNo} />
                    </dd>
                  </div>
                )}
                {customer && (
                  <div className="min-w-0 sm:col-span-2">
                    <dt className="text-xs text-fg-3">{t('billingAdmin.customerAccount')}</dt>
                    <dd className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-fg">
                      <Link className="font-medium text-fg underline decoration-line-strong underline-offset-4 hover:decoration-fg" to={`/admin/users/${customer.id}`}>
                        {customer.username}
                      </Link>
                      <span className="break-all text-fg-3">{customer.email}</span>
                    </dd>
                  </div>
                )}
                <div className="min-w-0">
                  <dt className="text-xs text-fg-3">{t('invoice.createdAt')}</dt>
                  <dd className="mt-1 tabular text-fg">{formatDate(invoice.createdAt)}</dd>
                </div>
                <div className="min-w-0">
                  <dt className="text-xs text-fg-3">{t('invoice.expiresTime')}</dt>
                  <dd className="mt-1 tabular text-fg">{invoice.expiresAt ? formatDate(invoice.expiresAt) : '—'}</dd>
                </div>
                <div className="min-w-0">
                  <dt className="text-xs text-fg-3">{t('invoice.paidAt')}</dt>
                  <dd className="mt-1 tabular text-fg">{invoice.paidAt ? formatDate(invoice.paidAt) : '—'}</dd>
                </div>
                <div className="min-w-0">
                  <dt className="text-xs text-fg-3">{t('common.updatedAt')}</dt>
                  <dd className="mt-1 tabular text-fg">{formatDate(invoice.updatedAt)}</dd>
                </div>
              </dl>
            </CardBody>
          </Card>
        </div>

        <aside className="lg:sticky lg:top-6">
          <Card className={stageClass} style={stageStyle(110)}>
            <CardHeader title={t('invoice.settlement')} />
            <CardBody className="space-y-4">
              <div className="space-y-2 text-[13px]">
                <div className="flex items-baseline justify-between gap-3">
                  <span className="text-fg-3">{t('invoice.original')}</span>
                  <span className="tabular text-fg-2">{money(original)}</span>
                </div>
                {discountNum > 0 && (
                  <div className="flex items-baseline justify-between gap-3">
                    <span className="min-w-0 break-words text-fg-3">
                      {discountLabel}
                      {invoice.couponCode && <span className="ml-1 font-mono text-xs text-fg-2">({invoice.couponCode})</span>}
                    </span>
                    <span className="tabular shrink-0 font-medium text-success-text">−{money(invoice.discount)}</span>
                  </div>
                )}
                <div className="flex items-baseline justify-between gap-3 border-t border-line pt-3">
                  <span className="font-medium text-fg">{t('invoice.total')}</span>
                  <span className="tabular text-2xl leading-none font-semibold tracking-tight text-fg">{money(invoice.amount)}</span>
                </div>
              </div>

              {settlement && <div className="space-y-3 border-t border-line pt-4">{settlement}</div>}
            </CardBody>
          </Card>
        </aside>
      </div>
    </div>
  );
}
