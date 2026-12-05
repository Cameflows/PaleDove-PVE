import type { ReactNode } from 'react';
import type { DiscountSource } from '@/shared/index';
import { useI18n } from '@/i18n';
import { cn } from '@/lib/cn';
import { formatMoney } from '@/lib/format';

/** 只用数字、留白与分隔线建立层级，不给金额卡片添加彩色背景。 */
export function BillingMetrics({
  items,
  busy,
  className,
}: {
  items: { label: ReactNode; value: ReactNode; hint?: ReactNode }[];
  busy?: boolean;
  className?: string;
}) {
  return (
    <dl
      aria-busy={busy}
      className={cn(
        'grid grid-cols-2 divide-line bg-surface transition-opacity lg:grid-cols-4 lg:divide-x',
        busy && 'opacity-75',
        className,
      )}
    >
      {items.map((item, i) => (
        <div
          key={i}
          className={cn(
            'min-w-0 px-4 py-3.5 sm:px-5',
            i >= 2 && 'border-t border-line lg:border-t-0',
            i % 2 === 1 && 'border-l border-line lg:border-l-0',
          )}
        >
          <dt className="truncate text-xs text-fg-3">{item.label}</dt>
          <dd className="mt-1 tabular text-xl leading-7 font-semibold tracking-tight break-words text-fg">{item.value}</dd>
          {item.hint && <dd className="mt-1 text-xs leading-5 text-fg-3">{item.hint}</dd>}
        </div>
      ))}
    </dl>
  );
}

export function DiscountCell({
  discount,
  source,
  code,
  currency,
}: {
  discount: string;
  source: DiscountSource | null;
  code: string | null;
  currency: string;
}) {
  const { t } = useI18n();
  return Number(discount) > 0 ? (
    <div className="md:text-right">
      <div className="tabular whitespace-nowrap text-success-text">−{formatMoney(discount, currency)}</div>
      <div className="mt-0.5 text-xs break-all text-fg-3">
        {t(source === 'NIGHT_MARKET' ? 'billingAdmin.nightDiscount' : source === 'COUPON' ? 'billingAdmin.couponDiscount' : 'billingAdmin.otherDiscount')}
        {source === 'COUPON' && code ? ` · ${code}` : ''}
      </div>
    </div>
  ) : (
    <span className="block text-fg-4 md:text-right">—</span>
  );
}

export const numericHeader = (label: ReactNode) => <span className="block md:text-right">{label}</span>;

export const billingTableClass =
  '[&_thead_tr]:bg-surface-2/40 [&_td]:px-3 [&_th]:px-3 [&_td:first-child]:pl-4 [&_th:first-child]:pl-4 [&_td:last-child]:pr-4 [&_th:last-child]:pr-4';
