import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useRef } from 'react';
import { useLocation } from 'react-router';
import type { InvoiceDTO, InvoiceType } from '../shared/index';
import { useT } from '@/i18n';
import {
  cancelInvoiceTransition,
  completeInvoiceCreation,
  startInvoiceTransition,
  useInvoiceTransition,
} from '@/lib/invoice-transition';
import { loaders, preload } from '@/lib/routes';

/** 三类消费（新购 / 续费 / 流量重置）共用提交反馈、账单缓存与平滑切页过渡，按钮保持锁定直到切页开始退场。 */
export function useCreateInvoice<T = void>({
  kind = 'PURCHASE',
  subject,
  mutationFn,
  onError,
  onCreated,
}: {
  kind?: InvoiceType;
  subject?: string | ((variables: T) => string | undefined);
  mutationFn: (variables: T) => Promise<{ invoice: InvoiceDTO }>;
  onError: (error: Error) => void;
  onCreated?: () => void;
}) {
  const t = useT();
  const qc = useQueryClient();
  const location = useLocation();
  const transition = useInvoiceTransition();
  const runIdRef = useRef<number | null>(null);

  const mutation = useMutation({
    mutationFn,
    // 账单生成已有独立的过渡卡片，不叠加顶部细进度条避免双轨闪烁
    meta: { progress: false },
    onMutate: (variables) => {
      preload(loaders.invoiceDetail);
      const preloadPromise = loaders.invoiceDetail().catch(() => undefined);
      const label = typeof subject === 'function' ? subject(variables) : subject;
      const runId = startInvoiceTransition({ kind, subject: label, originPath: location.pathname });
      runIdRef.current = runId;
      return { runId, preloadPromise };
    },
    onSuccess: ({ invoice }, _variables, context) => {
      qc.setQueryData(['invoice', invoice.id], invoice);
      void qc.invalidateQueries({ queryKey: ['invoices'] });
      void qc.invalidateQueries({ queryKey: ['billing-summary'] });
      onCreated?.();
      const runId = context?.runId ?? runIdRef.current;
      if (runId !== null) {
        void completeInvoiceCreation(runId, invoice, `/console/invoices/${invoice.id}`, context?.preloadPromise);
      }
    },
    onError: (error, _variables, context) => {
      cancelInvoiceTransition(context?.runId ?? runIdRef.current ?? undefined);
      onError(error);
    },
  });

  const holding =
    runIdRef.current !== null &&
    transition.runId === runIdRef.current &&
    (transition.phase === 'creating' || transition.phase === 'ready' || transition.phase === 'navigating');
  const opening = holding && (transition.phase === 'ready' || transition.phase === 'navigating');

  return {
    ...mutation,
    isPending: mutation.isPending || holding,
    loadingText: t(opening ? 'invoice.opening' : 'invoice.creating'),
  };
}
