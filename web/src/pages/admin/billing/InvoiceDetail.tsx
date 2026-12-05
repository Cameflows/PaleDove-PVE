import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ArrowUpRight, CreditCard, FileText, Wallet, X } from 'lucide-react';
import { Link, useParams, useSearchParams } from 'react-router';
import type { AdminInvoiceDTO } from '@/shared/index';
import { InvoiceLoading, InvoiceView } from '@/components/billing/InvoiceView';
import { Button, LinkButton } from '@/components/ui/button';
import { useConfirm } from '@/components/ui/confirm';
import { Alert, Empty, ErrorState } from '@/components/ui/misc';
import { useI18n } from '@/i18n';
import { api, errorText } from '@/lib/api';
import { formatMoney } from '@/lib/format';
import { adminInvoiceDetailOptions } from '@/lib/invoice-query';
import { useCurrency } from '@/lib/queries';
import { toast } from '@/lib/toast';

export default function AdminInvoiceDetail() {
  const { t } = useI18n();
  const qc = useQueryClient();
  const confirm = useConfirm();
  const currency = useCurrency();
  const { id } = useParams();
  const [params] = useSearchParams();
  const invoiceId = Number(id);
  const query = useQuery({ ...adminInvoiceDetailOptions(invoiceId), enabled: Number.isInteger(invoiceId) && invoiceId > 0 });

  const invalidate = (data: AdminInvoiceDTO) => {
    qc.setQueryData(['admin-invoice', invoiceId], data);
    void qc.invalidateQueries({ queryKey: ['admin-invoices'] });
    void qc.invalidateQueries({ queryKey: ['admin-billing-overview'] });
    void qc.invalidateQueries({ queryKey: ['admin-billing-records'] });
    void qc.invalidateQueries({ queryKey: ['admin-orders'] });
  };

  const settle = useMutation({
    mutationFn: () => api.post<AdminInvoiceDTO>(`/admin/billing/invoices/${invoiceId}/pay`),
    onSuccess: (data) => {
      invalidate(data);
      toast.success(t('billingAdmin.adminSettled'));
    },
    onError: (e) => toast.error(errorText(e)),
  });

  const cancel = useMutation({
    mutationFn: () => api.post<AdminInvoiceDTO>(`/admin/billing/invoices/${invoiceId}/cancel`),
    onSuccess: (data) => {
      invalidate(data);
      toast.success(t('billingAdmin.adminCanceled'));
    },
    onError: (e) => toast.error(errorText(e)),
  });

  if (query.isLoading) return <InvoiceLoading />;
  if (query.isError) return <ErrorState error={query.error} onRetry={() => void query.refetch()} />;
  const invoice = query.data;
  if (!invoice) return <Empty icon={<FileText />} title={t('invoice.notFound')} />;

  const back = new URLSearchParams(params);
  back.set('tab', 'invoices');
  const money = (v: number | string) => formatMoney(v, currency);
  const pending = invoice.status === 'PENDING';
  const amountCents = Math.round(Number(invoice.amount) * 100);
  const userBalanceCents = invoice.user.balance !== undefined ? Math.round(Number(invoice.user.balance) * 100) : null;
  const shortfallCents = userBalanceCents !== null ? Math.max(0, amountCents - userBalanceCents) : 0;

  const askSettle = async () => {
    const ok = await confirm({
      title: t('billingAdmin.adminSettleTitle', { no: invoice.no }),
      description: t('billingAdmin.adminSettleDesc', { user: invoice.user.username, amount: money(invoice.amount) }),
      confirmText: t('billingAdmin.adminSettle'),
    });
    if (ok) settle.mutate();
  };

  const askCancel = async () => {
    const ok = await confirm({
      title: t('billingAdmin.adminCancelTitle', { no: invoice.no }),
      description: t('billingAdmin.adminCancelDesc'),
      confirmText: t('billingAdmin.adminCancel'),
      danger: true,
    });
    if (ok) cancel.mutate();
  };

  const settlement = (
    <div className="space-y-3">
      <div className="space-y-1.5 rounded-lg bg-surface-2 px-3 py-2.5 text-xs">
        <div className="flex items-baseline justify-between gap-2">
          <span className="text-fg-3">{t('billingAdmin.customerAccount')}</span>
          <Link to={`/admin/users/${invoice.user.id}`} className="font-medium text-fg underline decoration-line-strong underline-offset-4 hover:decoration-fg">
            {invoice.user.username}
          </Link>
        </div>
        {invoice.user.balance !== undefined && (
          <div className="flex items-baseline justify-between gap-2">
            <span className="text-fg-3">{t('billingAdmin.customerBalance')}</span>
            <Link
              to={`/admin/users/${invoice.user.id}?tab=balance`}
              className="tabular inline-flex items-center gap-1 font-medium text-fg hover:underline"
            >
              <Wallet className="size-3 text-fg-3" />
              {money(invoice.user.balance)}
            </Link>
          </div>
        )}
      </div>

      {pending && (
        <>
          {shortfallCents > 0 && (
            <Alert tone="warning">{t('billingAdmin.customerInsufficient', { amount: money(shortfallCents / 100) })}</Alert>
          )}
          <Button
            variant="primary"
            className="w-full justify-center"
            icon={<CreditCard />}
            onClick={() => void askSettle()}
            loading={settle.isPending}
            disabled={cancel.isPending || shortfallCents > 0}
          >
            {t('billingAdmin.adminSettle')}
          </Button>
          <Button
            variant="danger-ghost"
            className="w-full justify-center"
            icon={<X />}
            onClick={() => void askCancel()}
            loading={cancel.isPending}
            disabled={settle.isPending}
          >
            {t('billingAdmin.adminCancel')}
          </Button>
        </>
      )}

      {invoice.status === 'PAID' && invoice.instanceId && (
        <LinkButton variant="primary" className="w-full justify-center" icon={<ArrowUpRight />} to={`/admin/instances/${invoice.instanceId}`}>
          {t('invoice.openInstance')}
        </LinkButton>
      )}
    </div>
  );

  return (
    <InvoiceView
      invoice={invoice}
      customer={invoice.user}
      backTo={`/admin/billing?${back}`}
      instanceLink={invoice.instanceId ? `/admin/instances/${invoice.instanceId}` : undefined}
      settlement={settlement}
    />
  );
}
