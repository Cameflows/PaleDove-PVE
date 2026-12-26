import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { AlertTriangle, RefreshCw, Shield, ShieldCheck } from 'lucide-react';
import { useState } from 'react';
import type { NodeDTO, NodeProtectionOverviewDTO, ProtectionExecutionMode } from '../../../shared/index';
import { Button } from '@/components/ui/button';
import { Modal } from '@/components/ui/dialog';
import { Select } from '@/components/ui/select';
import { Alert, Badge, Card, Skeleton, type Tone } from '@/components/ui/misc';
import { useT } from '@/i18n';
import { api, errorText } from '@/lib/api';
import { formatDate } from '@/lib/format';
import { toast } from '@/lib/toast';

function handoverTone(handover: NodeProtectionOverviewDTO['handover']): Tone {
  return handover === 'NONE' ? 'neutral' : 'warning';
}

export function NodeProtectionCard({ node }: { node: NodeDTO }) {
  const t = useT();
  const qc = useQueryClient();
  const [forceOpen, setForceOpen] = useState(false);

  const q = useQuery({
    queryKey: ['node-protection', node.id],
    queryFn: () => api.get<NodeProtectionOverviewDTO>(`/admin/nodes/${node.id}/protection`),
    refetchInterval: 15_000,
  });

  const sync = useMutation({
    mutationFn: () => api.post<NodeProtectionOverviewDTO>(`/admin/nodes/${node.id}/protection/sync`),
    onSuccess: (data) => {
      qc.setQueryData(['node-protection', node.id], data);
      toast.success(t('nodeProtection.syncSubmitted'));
    },
    onError: (e) => toast.fromError(e),
  });

  const switchMode = useMutation({
    mutationFn: (vars: { mode: ProtectionExecutionMode; force?: boolean }) =>
      api.put<NodeProtectionOverviewDTO>(`/admin/nodes/${node.id}/protection/mode`, vars),
    onSuccess: (data) => {
      qc.setQueryData(['node-protection', node.id], data);
      void qc.invalidateQueries({ queryKey: ['admin-node', node.id] });
      setForceOpen(false);
      toast.success(t('common.saved'));
    },
    onError: (e) => toast.fromError(e),
  });

  const d = q.data;
  const effectiveSelectValue: ProtectionExecutionMode =
    d?.handover === 'TO_AGENT' ? 'agent' : d?.handover === 'TO_PANEL' ? 'panel' : d?.mode ?? 'panel';
  const waitingSync = !!d && d.mode === 'agent' && (d.syncedVersion ?? 0) < d.ruleVersion;

  const onSelectMode = (next: ProtectionExecutionMode) => {
    if (!d) return;
    if (next === effectiveSelectValue) return;
    if (next === 'panel' && !d.agentOnline && (d.mode === 'agent' || d.handover !== 'NONE')) {
      setForceOpen(true);
      return;
    }
    switchMode.mutate({ mode: next, force: false });
  };

  return (
    <Card>
      <div className="flex flex-wrap items-start justify-between gap-3 border-b border-line px-4 py-3.5 sm:px-5">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="flex items-center gap-1.5 text-[15px] font-semibold text-fg">
              {d?.mode === 'agent' ? <ShieldCheck className="size-4 text-success-text" /> : <Shield className="size-4 text-fg-3" />}
              {t('nodeProtection.title')}
            </h3>
            {d && (
              <Badge tone={d.mode === 'agent' ? 'success' : 'neutral'}>
                {t(d.mode === 'agent' ? 'nodeProtection.modeAgent' : 'nodeProtection.modePanel')}
              </Badge>
            )}
            {d && d.handover !== 'NONE' && (
              <Badge tone={handoverTone(d.handover)}>
                {t(d.handover === 'TO_AGENT' ? 'nodeProtection.handoverToAgent' : 'nodeProtection.handoverToPanel')}
              </Badge>
            )}
            {d && d.stale && (
              <Badge tone="warning">{t('protection.status.STALE')}</Badge>
            )}
            {waitingSync && !d.stale && (
              <Badge tone="primary">{t('protection.status.WAITING_SYNC')}</Badge>
            )}
          </div>
          <p className="mt-0.5 text-xs text-fg-3">{t('nodeProtection.desc')}</p>
          {d && (d.diskAgentMissing
            ? <p className="mt-1 text-xs text-warning-text">{t('nodeProtection.diskAgentMissing')}</p>
            : <p className="mt-1 text-xs text-fg-2">{t(d.diskManaged ? 'nodeProtection.diskAgent' : 'nodeProtection.diskPanel')}</p>)}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {d && (
            <Select<ProtectionExecutionMode>
              aria-label={t('nodeProtection.execMode')}
              className="w-52 text-xs"
              value={effectiveSelectValue}
              disabled={switchMode.isPending || d.handover !== 'NONE' || (d.counts.pendingCommands > 0 && d.agentOnline)}
              options={[
                {
                  value: 'agent',
                  label: t('nodeProtection.modeAgent'),
                  description: d.agentSupported && d.agentOnline ? t('nodeProtection.modeAgentDesc') : t('nodeProtection.agentUnsupportedDesc'),
                  disabled: !d.agentSupported || !d.agentOnline,
                },
                {
                  value: 'panel',
                  label: t('nodeProtection.modePanel'),
                  description: t('nodeProtection.modePanelDesc'),
                },
              ]}
              onChange={onSelectMode}
            />
          )}
          <Button size="sm" variant="ghost" icon={<RefreshCw />} loading={sync.isPending} onClick={() => sync.mutate()}>
            {t('nodeProtection.resync')}
          </Button>
          <Button size="sm" variant="ghost" icon={<RefreshCw />} loading={q.isFetching} onClick={() => void q.refetch()}>
            {t('common.refresh')}
          </Button>
        </div>
      </div>

      {q.isLoading && !d ? (
        <div className="grid gap-3 p-4 sm:grid-cols-4 sm:p-5">
          {Array.from({ length: 4 }, (_, i) => (
            <Skeleton key={i} className="h-16 w-full" />
          ))}
        </div>
      ) : q.error ? (
        <div className="p-4 sm:p-5">
          <Alert tone="danger">{errorText(q.error)}</Alert>
        </div>
      ) : d ? (
        <div className="space-y-4 p-4 sm:p-5">
          {d.counts.pendingCommands > 0 && (
            <Alert tone="warning">{t('nodeProtection.pendingCommands', { n: d.counts.pendingCommands })}</Alert>
          )}
          {(d.mode === 'agent' || d.handover !== 'NONE') && !d.agentOnline && (
            <Alert tone="warning" title={t('nodeProtection.offlineTitle')}>
              <div className="space-y-1">
                <p>{t('nodeProtection.offlineDesc')}</p>
                {d.handover !== 'NONE' && (
                  <Button size="sm" variant="ghost" onClick={() => setForceOpen(true)}>
                    {t('nodeProtection.forceConfirm')}
                  </Button>
                )}
                {d.reportedAt && (
                  <p className="text-xs opacity-90">
                    {t('nodeProtection.lastReportedAt')}: {formatDate(d.reportedAt, 'YYYY/MM/DD HH:mm:ss')}
                  </p>
                )}
              </div>
            </Alert>
          )}

          {d.lastError && (
            <Alert tone="danger">
              <span className="break-words">{d.lastError}</span>
            </Alert>
          )}

          {/* 核心统计指标 */}
          <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-5">
            <div className="rounded-lg border border-line bg-surface-2/50 px-3.5 py-2.5">
              <div className="text-xs text-fg-3">{t('nodeProtection.protectedCount')}</div>
              <div className="tabular mt-1 text-xl font-semibold text-fg">{d.counts.protected}</div>
            </div>
            <div className="rounded-lg border border-line bg-surface-2/50 px-3.5 py-2.5">
              <div className="text-xs text-fg-3">{t('nodeProtection.cpuLimitedCount')}</div>
              <div className={`tabular mt-1 text-xl font-semibold ${d.counts.cpuLimited > 0 ? 'text-warning-text' : 'text-fg'}`}>
                {d.counts.cpuLimited}
              </div>
            </div>
            <div className="rounded-lg border border-line bg-surface-2/50 px-3.5 py-2.5">
              <div className="text-xs text-fg-3">{t('nodeProtection.networkLimitedCount')}</div>
              <div className={`tabular mt-1 text-xl font-semibold ${d.counts.networkLimited > 0 ? 'text-warning-text' : 'text-fg'}`}>
                {d.counts.networkLimited}
              </div>
            </div>
            <div className="rounded-lg border border-line bg-surface-2/50 px-3.5 py-2.5">
              <div className="text-xs text-fg-3">{t('nodeProtection.diskLimitedCount')}</div>
              <div className={`tabular mt-1 text-xl font-semibold ${d.counts.diskLimited > 0 ? 'text-warning-text' : 'text-fg'}`}>
                {d.counts.diskLimited}
              </div>
            </div>
            <div className="rounded-lg border border-line bg-surface-2/50 px-3.5 py-2.5">
              <div className="text-xs text-fg-3">{t('nodeProtection.errorCount')}</div>
              <div className={`tabular mt-1 text-xl font-semibold ${d.counts.errors > 0 ? 'text-danger-text' : 'text-fg'}`}>
                {d.counts.errors}
              </div>
            </div>
          </div>

          {/* 协议与同步详情 */}
          <dl className="grid gap-x-6 gap-y-2.5 rounded-lg border border-line bg-surface-2/30 px-4 py-3 text-xs sm:grid-cols-2 lg:grid-cols-4">
            <div>
              <dt className="text-fg-3">{t('nodeProtection.agentSupport')}</dt>
              <dd className="mt-0.5 font-medium text-fg">
                {d.agentSupported ? (
                  <span className="text-success-text">{t('nodeProtection.supported')}</span>
                ) : (
                  <span className="text-fg-3">{t('nodeProtection.unsupported')}</span>
                )}
                {d.agentVersion && <span className="ml-1.5 font-mono text-fg-3">v{d.agentVersion}</span>}
              </dd>
            </div>
            <div>
              <dt className="text-fg-3">{t('nodeProtection.ruleVersion')}</dt>
              <dd className="tabular mt-0.5 font-mono text-fg">
                v{d.syncedVersion ?? 0} / v{d.ruleVersion}
                <span className="ml-1.5 text-fg-3">(gen #{d.generation})</span>
              </dd>
            </div>
            <div>
              <dt className="text-fg-3">{t('nodeProtection.lastSyncedAt')}</dt>
              <dd className="mt-0.5 text-fg-2">
                {d.syncedAt ? formatDate(d.syncedAt, 'YYYY/MM/DD HH:mm:ss') : '—'}
              </dd>
            </div>
            <div>
              <dt className="text-fg-3">{t('nodeProtection.lastReportedAt')}</dt>
              <dd className="mt-0.5 text-fg-2">
                {d.reportedAt ? formatDate(d.reportedAt, 'YYYY/MM/DD HH:mm:ss') : '—'}
              </dd>
            </div>
          </dl>

          {/* 最近节点防护事件 */}
          {d.events.length > 0 && (
            <details className="rounded-lg border border-line">
              <summary className="cursor-pointer px-3.5 py-2 text-xs font-medium text-fg-2 select-none hover:text-fg">
                {t('nodeProtection.recentEvents', { n: d.events.length })}
              </summary>
              <div className="divide-y divide-line border-t border-line text-xs">
                {d.events.slice(0, 10).map((ev) => (
                  <div key={ev.id} className="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2">
                    <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                      <Badge tone={ev.action === 'ERROR' ? 'danger' : ev.action === 'TRIGGERED' ? 'warning' : 'neutral'}>
                        {t(`protection.event.${ev.action}` as const)}
                      </Badge>
                      <span className="font-medium text-fg">{t(`protection.kind.${ev.kind}` as const)}</span>
                      {ev.instanceName && <span className="font-mono text-fg-2">{ev.instanceName}</span>}
                      {ev.reason && <span className="text-fg-3">{ev.reason}</span>}
                      {ev.error && <span className="text-danger-text">{ev.error}</span>}
                    </div>
                    <span className="shrink-0 text-fg-3">{formatDate(ev.createdAt, 'MM-DD HH:mm:ss')}</span>
                  </div>
                ))}
              </div>
            </details>
          )}
        </div>
      ) : null}

      <Modal
        open={forceOpen}
        onOpenChange={setForceOpen}
        title={t('nodeProtection.forceModalTitle')}
        description={t('nodeProtection.forceModalDesc')}
        footer={
          <>
            <Button onClick={() => setForceOpen(false)}>{t('common.cancel')}</Button>
            <Button
              variant="danger"
              icon={<AlertTriangle />}
              loading={switchMode.isPending}
              onClick={() => switchMode.mutate({ mode: 'panel', force: true })}
            >
              {t('nodeProtection.forceConfirm')}
            </Button>
          </>
        }
      >
        <Alert tone="warning">{t('nodeProtection.forceModalWarn')}</Alert>
      </Modal>
    </Card>
  );
}
