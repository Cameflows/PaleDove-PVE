import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ArrowUpRight, CreditCard, FileText, Plus, X } from 'lucide-react';
import { useRef } from 'react';
import { useLocation, useParams } from 'react-router';
import type { InvoiceDTO } from '@/shared/index';
import { InvoiceLoading, InvoiceView } from '@/components/billing/InvoiceView';
import { Button, LinkButton } from '@/components/ui/button';
import { useConfirm } from '@/components/ui/confirm';
import { Alert, Empty, ErrorState } from '@/components/ui/misc';
import { useI18n } from '@/i18n';
import { api, errorText } from '@/lib/api';
import { formatMoney } from '@/lib/format';
import { invoiceDetailOptions } from '@/lib/invoice-query';
import {
  cancelInvoiceTransition,
  completeInvoiceCreation,
  startInvoiceTransition,
  useInvoiceTransition,
} from '@/lib/invoice-transition';
import { useCurrency, useMe } from '@/lib/queries';
import { loaders, preload } from '@/lib/routes';
import { toast } from '@/lib/toast';

export default function InvoiceDetail() {
  const { t } = useI18n();
  const qc = useQueryClient();
  const confirm = useConfirm();
  const location = useLocation();
  const currency = useCurrency();
  const { data: me } = useMe();
  const { id } = useParams<{ id: string }>();
  const invoiceId = Number(id);
  const transition = useInvoiceTransition();
  const payRunRef = useRef<number | null>(null);
  const query = useQuery({ ...invoiceDetailOptions(invoiceId), enabled: Number.isInteger(invoiceId) && invoiceId > 0 });

  const pay = useMutation({
    mutationFn: () => api.post<InvoiceDTO>(`/invoices/${invoiceId}/pay`),
    meta: { progress: false },
    onMutate: () => {
      const current = query.data ?? qc.getQueryData<InvoiceDTO>(['invoice', invoiceId]) ?? null;
      preload(loaders.instanceDetail);
      const instanceDetailPreload = loaders.instanceDetail().catch(() => undefined);
      const runId = startInvoiceTransition({
        mode: 'pay',
        kind: current?.type ?? 'PURCHASE',
        invoice: current,
        originPath: location.pathname,
      });
      payRunRef.current = runId;
      return { runId, instanceDetailPreload };
    },
    onSuccess: (data, _vars, context) => {
      qc.setQueryData(['invoice', invoiceId], data);
      void qc.invalidateQueries({ queryKey: ['invoices'] });
      void qc.invalidateQueries({ queryKey: ['me'] });
      void qc.invalidateQueries({ queryKey: ['billing-summary'] });
      void qc.invalidateQueries({ queryKey: ['billing-logs'] });
      void qc.invalidateQueries({ queryKey: ['billing-orders'] });
      void qc.invalidateQueries({ queryKey: ['instances'] });
      if (data.instanceId) void qc.invalidateQueries({ queryKey: ['instance', data.instanceId] });
      void qc.invalidateQueries({ queryKey: ['night-market'] });
      void qc.invalidateQueries({ queryKey: ['night-offer'] });
      void qc.invalidateQueries({ queryKey: ['invoice'] });
      const runId = context?.runId ?? payRunRef.current;
      if (data.status === 'PAID' && runId !== null) {
        const targetPath = data.instanceId ? `/console/instances/${data.instanceId}` : '/console/instances';
        const preloadTarget = data.instanceId ? context?.instanceDetailPreload : loaders.instances().catch(() => undefined);
        void completeInvoiceCreation(runId, data, targetPath, preloadTarget);
      } else {
        cancelInvoiceTransition(runId ?? undefined);
      }
    },
    onError: (e, _vars, context) => {
      cancelInvoiceTransition(context?.runId ?? payRunRef.current ?? undefined);
      toast.error(errorText(e));
    },
  });

  const cancel = useMutation({
    mutationFn: () => api.post<InvoiceDTO>(`/invoices/${invoiceId}/cancel`),
    onSuccess: (data) => {
      toast.success(t('invoice.cancelSuccess'));
      qc.setQueryData(['invoice', invoiceId], data);
      void qc.invalidateQueries({ queryKey: ['invoices'] });
      void qc.invalidateQueries({ queryKey: ['billing-summary'] });
      void qc.invalidateQueries({ queryKey: ['night-market'] });
    },
    onError: (e) => toast.error(errorText(e)),
  });

  if (query.isLoading) return <InvoiceLoading />;
  if (query.isError && !query.data) return <ErrorState error={query.error} onRetry={() => void query.refetch()} />;
  const invoice = query.data;
  if (!invoice) return <Empty icon={<FileText />} title={t('invoice.notFound')} />;

  const pending = invoice.status === 'PENDING';
  const amountCents = Math.round(Number(invoice.amount) * 100);
  const balanceCents = me ? Math.round(Number(me.balance) * 100) : null;
  const shortfallCents = balanceCents !== null ? Math.max(0, amountCents - balanceCents) : 0;
  const remainingCents = balanceCents !== null ? balanceCents - amountCents : null;
  const money = (v: number | string) => formatMoney(v, currency);

  const payingHold =
    payRunRef.current !== null &&
    transition.runId === payRunRef.current &&
    (transition.phase === 'creating' || transition.phase === 'ready' || transition.phase === 'navigating');
  const paying = pay.isPending || payingHold;
  const payingText = t(payingHold && (transition.phase === 'ready' || transition.phase === 'navigating') ? 'invoice.paySuccess' : 'invoice.paying');

  const askCancel = async () => {
    const ok = await confirm({
      title: t('invoice.cancelConfirmTitle', { no: invoice.no }),
      description: t('invoice.cancelConfirmDesc'),
      confirmText: t('invoice.cancel'),
      danger: true,
    });
    if (ok) cancel.mutate();
  };

  const settlement = pending ? (
    <div className="space-y-3">
      {me && (
        <div className="space-y-1.5 rounded-lg bg-surface-2 px-3 py-2.5 text-xs">
          <div className="flex items-baseline justify-between gap-2">
            <span className="text-fg-3">{t('invoice.availableBalance')}</span>
            <span className="tabular font-medium text-fg">{money(me.balance)}</span>
          </div>
          {shortfallCents === 0 && remainingCents !== null && (
            <div className="flex items-baseline justify-between gap-2">
              <span className="text-fg-3">{t('invoice.balanceAfterPay')}</span>
              <span className="tabular font-medium text-fg-2">{money(remainingCents / 100)}</span>
            </div>
          )}
        </div>
      )}

      {shortfallCents > 0 ? (
        <>
          <Alert tone="warning">{t('invoice.shortfallAlert', { amount: money(shortfallCents / 100) })}</Alert>
          <LinkButton
            variant="primary"
            className="w-full justify-center"
            icon={<Plus />}
            to={`/console/billing?topup=1&amount=${(shortfallCents / 100).toFixed(2)}`}
          >
            {t('invoice.topUpShortfall', { amount: money(shortfallCents / 100) })}
          </LinkButton>
          <Button
            className="w-full justify-center"
            icon={<CreditCard />}
            onClick={() => pay.mutate()}
            loading={paying}
            loadingText={payingText}
            disabled={cancel.isPending}
          >
            {t('invoice.confirmBalancePay')}
          </Button>
        </>
      ) : (
        <Button
          variant="primary"
          className="w-full justify-center"
          icon={<CreditCard />}
          onClick={() => pay.mutate()}
          loading={paying}
          loadingText={payingText}
          disabled={cancel.isPending}
        >
          {t('invoice.confirmBalancePay')}
        </Button>
      )}

      <Button
        variant="ghost"
        className="w-full justify-center"
        icon={<X />}
        onClick={() => void askCancel()}
        loading={cancel.isPending}
        disabled={paying}
      >
        {t('invoice.cancel')}
      </Button>
    </div>
  ) : invoice.status === 'PAID' && invoice.instanceId ? (
    <LinkButton variant="primary" className="w-full justify-center" icon={<ArrowUpRight />} to={`/console/instances/${invoice.instanceId}`}>
      {t('invoice.openInstance')}
    </LinkButton>
  ) : undefined;

  const reveal =
    transition.phase === 'navigating' && transition.invoice?.id === invoice.id
      ? 'hold'
      : transition.revealedInvoiceId === invoice.id
        ? 'enter'
        : 'none';

  return (
    <InvoiceView
      invoice={invoice}
      backTo="/console/invoices"
      instanceLink={invoice.instanceId ? `/console/instances/${invoice.instanceId}` : undefined}
      settlement={settlement}
      reveal={reveal}
    />
  );
}
