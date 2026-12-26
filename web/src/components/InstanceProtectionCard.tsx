import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { HardDrive, Radio, RefreshCw, Shield, Unlock } from 'lucide-react';
import type { AdminInstanceDTO, InstanceProtectionDetailDTO, InstanceProtectionResourceDTO, ProtectionKind, ProtectionResourceStatus } from '../shared/index';
import { Button } from '@/components/ui/button';
import { useConfirm } from '@/components/ui/confirm';
import { Alert, Badge, Card, Skeleton, type Tone } from '@/components/ui/misc';
import { useInvalidateInstance } from '@/hooks/instances';
import { useI18n } from '@/i18n';
import { api, errorText } from '@/lib/api';
import { dayjs, formatDate } from '@/lib/format';
import { toast } from '@/lib/toast';

function statusTone(status: ProtectionResourceStatus): Tone {
  switch (status) {
    case 'LIMITED':
      return 'warning';
    case 'OBSERVING':
      return 'warning';
    case 'RESTORING':
    case 'WAITING_SYNC':
      return 'primary';
    case 'ERROR':
      return 'danger';
    default:
      return 'success';
  }
}

function formatDurationMs(ms: number): string {
  if (ms <= 0) return '0s';
  const totalSec = Math.floor(ms / 1000);
  const h = Math.floor(totalSec / 3600);
  const m = Math.floor((totalSec % 3600) / 60);
  const s = totalSec % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

export function InstanceProtectionCard({ inst }: { inst: AdminInstanceDTO }) {
  const { t } = useI18n();
  const qc = useQueryClient();
  const confirm = useConfirm();
  const invalidateInstance = useInvalidateInstance(inst.id);

  const q = useQuery({
    queryKey: ['instance-protection', inst.id],
    queryFn: () => api.get<InstanceProtectionDetailDTO>(`/admin/instances/${inst.id}/protection`),
    refetchInterval: 15_000,
  });

  const release = useMutation({
    mutationFn: (kind: ProtectionKind | 'all') =>
      api.post<{ status: string; via: string }>(`/admin/instances/${inst.id}/protection/release`, { kind }),
    onSuccess: (res) => {
      toast.success(
        res.via === 'agent' && res.status === 'PENDING'
          ? t('instanceProtection.releasePendingToast')
          : t('instanceProtection.releaseDoneToast'),
      );
      void qc.invalidateQueries({ queryKey: ['instance-protection', inst.id] });
      invalidateInstance();
    },
    onError: (e) => toast.fromError(e),
  });

  const d = q.data;
  const now = Date.now();

  const onRelease = async (kind: ProtectionKind) => {
    const label = t(`protection.${kind}`);
    const isAgent = d?.[kind].source === 'agent';
    const ok = await confirm({
      title: t('instanceProtection.releaseTitle', { kind: label }),
      description: t(isAgent ? 'instanceProtection.releaseDescAgent' : 'instanceProtection.releaseDescPanel'),
      confirmText: t('instanceProtection.releaseAction'),
    });
    if (ok) release.mutate(kind);
  };

  const renderSection = (kind: ProtectionKind, res: InstanceProtectionResourceDTO) => {
    const unit = kind === 'cpu' ? '%' : kind === 'network' ? 'Mbps' : 'MB/s';
    const Icon = kind === 'cpu' ? Shield : kind === 'network' ? Radio : HardDrive;
    const hasCap = res.appliedLimit != null || res.status === 'LIMITED' || res.status === 'RESTORING';
    const showStatus = res.enabled || hasCap || res.status === 'ERROR';
    const remainingMs = res.until ? Math.max(0, res.until - now) : 0;
    const observingMs = res.observingSince ? Math.max(0, now - res.observingSince) : 0;

    return (
      <div key={kind} className="space-y-2.5 rounded-lg border border-line bg-surface-2/40 p-3.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            <Icon className="size-3.5 text-fg-2" aria-hidden />
            <span className="text-xs font-semibold text-fg">{t(`protection.${kind}`)}</span>
            <Badge tone={showStatus ? statusTone(res.status) : 'neutral'}>
              {showStatus ? t(`protection.status.${res.status}` as const) : t('protection.off')}
            </Badge>
            <Badge tone="neutral">
              {res.source === 'agent' ? 'Agent' : t('instanceProtection.sourcePanel')}
            </Badge>
          </div>
          {hasCap && !res.pendingRelease && (
            <Button
              size="sm"
              variant="ghost"
              icon={<Unlock />}
              loading={release.isPending && release.variables === kind}
              disabled={res.source === 'agent' && (d?.handover !== 'NONE' || !d.agentOnline || (kind === 'disk' && d.diskAgentMissing))}
              onClick={() => void onRelease(kind)}
            >
              {t('instanceProtection.releaseAction')}
            </Button>
          )}
          {res.pendingRelease && (
            <Badge tone="primary">{t('instanceProtection.releasePendingBadge')}</Badge>
          )}
        </div>

        <dl className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-xs sm:grid-cols-3">
          <div>
            <dt className="text-fg-3">{t('instanceProtection.usageRatio')}</dt>
            <dd className="tabular font-medium text-fg">
              {res.usagePercent != null ? `${res.usagePercent.toFixed(1)}%` : '—'}
              {kind === 'network' && res.currentMbps != null && (
                <span className="ml-1 text-fg-3">({res.currentMbps.toFixed(2)} Mbps)</span>
              )}
            </dd>
          </div>
          <div>
            <dt className="text-fg-3">{t('instanceProtection.normalLimit')}</dt>
            <dd className="tabular text-fg">
              {kind === 'disk'
                ? t('instanceProtection.diskPair', { read: inst.diskRead || '—', write: inst.diskWrite || '—' })
                : res.normalLimit != null ? `${res.normalLimit} ${unit}` : t('nodeDetail.unlimited')}
            </dd>
          </div>
          <div>
            <dt className="text-fg-3">{t('instanceProtection.tempLimit')}</dt>
            <dd className={`tabular font-medium ${res.appliedLimit != null ? 'text-warning-text' : 'text-fg-3'}`}>
              {res.appliedLimit != null ? `${res.appliedLimit} ${unit}` : '—'}
            </dd>
          </div>
          {kind === 'disk' && res.diskRates && (
            <div>
              <dt className="text-fg-3">{t('instanceProtection.diskRates')}</dt>
              <dd className="tabular text-fg">
                {t('instanceProtection.diskPair', { read: res.diskRates[0], write: res.diskRates[1] })}
              </dd>
            </div>
          )}
          {res.effectiveLimit != null && kind !== 'disk' && (
            <div>
              <dt className="text-fg-3">{t('instanceProtection.effectiveLimit')}</dt>
              <dd className="tabular font-medium text-fg">
                {kind === 'cpu'
                  ? t('instanceProtection.cpuCores', { n: res.effectiveLimit })
                  : t('instanceProtection.nicRate', { n: res.effectiveLimit })}
              </dd>
            </div>
          )}
          {res.sampledAt != null && (
            <div>
              <dt className="text-fg-3">{t('instanceProtection.sampledAt')}</dt>
              <dd className="tabular text-fg">{dayjs(res.sampledAt).format('MM-DD HH:mm:ss')}</dd>
            </div>
          )}
          {res.status === 'OBSERVING' && res.observingSince != null && (
            <div>
              <dt className="text-fg-3">{t('instanceProtection.observingDuration')}</dt>
              <dd className="tabular text-warning-text">{formatDurationMs(observingMs)}</dd>
            </div>
          )}
          {res.until != null && (
            <>
              <div>
                <dt className="text-fg-3">{t('instanceProtection.recoveryAt')}</dt>
                <dd className="tabular text-fg">{dayjs(res.until).format('MM-DD HH:mm:ss')}</dd>
              </div>
              <div>
                <dt className="text-fg-3">{t('instanceProtection.remaining')}</dt>
                <dd className="tabular text-fg">
                  {remainingMs > 0 ? formatDurationMs(remainingMs) : t('protection.pending')}
                </dd>
              </div>
            </>
          )}
        </dl>

        {kind === 'disk' && d?.diskAgentMissing && (
          <p className="text-xs text-warning-text">{t('nodeProtection.diskAgentMissing')}</p>
        )}
        {res.reason && (
          <p className="text-xs text-fg-3">
            {t('instanceProtection.reason')}: <span className="text-fg-2">{res.reason}</span>
          </p>
        )}
        {res.lastError && (
          <p className="break-words text-xs text-danger-text">{res.lastError}</p>
        )}
      </div>
    );
  };

  return (
    <Card className="overflow-hidden">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-3">
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="text-[14px] font-semibold text-fg">{t('instanceProtection.title')}</h3>
          {d && (
            <Badge tone={d.mode === 'agent' ? 'success' : 'neutral'}>
              {t(d.mode === 'agent' ? 'nodeProtection.modeAgent' : 'nodeProtection.modePanel')}
            </Badge>
          )}
          {d?.stale && <Badge tone="warning">{t('protection.status.STALE')}</Badge>}
          {d && d.handover !== 'NONE' && (
            <Badge tone="primary">{t(d.handover === 'TO_AGENT' ? 'nodeProtection.handoverToAgent' : 'nodeProtection.handoverToPanel')}</Badge>
          )}
          {d?.waitingSync && !d.stale && <Badge tone="primary">{t('protection.status.WAITING_SYNC')}</Badge>}
        </div>
        <div className="flex items-center gap-2 text-xs text-fg-3">
          {d?.reportedAt && (
            <span>
              {t('instanceProtection.lastSync')}: {formatDate(d.reportedAt, 'MM-DD HH:mm:ss')}
            </span>
          )}
          <Button size="sm" variant="ghost" icon={<RefreshCw />} loading={q.isFetching} onClick={() => void q.refetch()}>
            {t('common.refresh')}
          </Button>
        </div>
      </div>

      {q.isLoading && !d ? (
        <div className="grid gap-3 p-4 sm:grid-cols-2">
          <Skeleton className="h-28 w-full" />
          <Skeleton className="h-28 w-full" />
        </div>
      ) : q.error ? (
        <div className="p-4">
          <Alert tone="danger">{errorText(q.error)}</Alert>
        </div>
      ) : d ? (
        <div className="space-y-3 p-4">
          {d.stale && (
            <Alert tone="warning">
              {t('instanceProtection.staleWarn', {
                time: d.reportedAt ? formatDate(d.reportedAt, 'YYYY/MM/DD HH:mm:ss') : '—',
              })}
            </Alert>
          )}

          <div className="grid gap-3 lg:grid-cols-2">
            {renderSection('cpu', d.cpu)}
            {renderSection('network', d.network)}
            {(d.disk.enabled || d.disk.appliedLimit != null) && renderSection('disk', d.disk)}
          </div>

          {d.events.length > 0 && (
            <details className="rounded-lg border border-line">
              <summary className="cursor-pointer px-3.5 py-2 text-xs font-medium text-fg-2 select-none hover:text-fg">
                {t('instanceProtection.history', { n: d.events.length })}
              </summary>
              <div className="divide-y divide-line border-t border-line text-xs">
                {d.events.map((ev) => (
                  <div key={ev.id} className="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2">
                    <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                      <Badge tone={ev.action === 'ERROR' ? 'danger' : ev.action === 'TRIGGERED' ? 'warning' : 'neutral'}>
                        {t(`protection.event.${ev.action}` as const)}
                      </Badge>
                      <span className="font-medium text-fg">{t(`protection.kind.${ev.kind}` as const)}</span>
                      <Badge tone="neutral">{ev.source === 'agent' ? 'Agent' : t('instanceProtection.sourcePanel')}</Badge>
                      {ev.limitValue != null && (
                        <span className="tabular font-mono text-fg-2">
                          {ev.limitValue}
                          {ev.kind === 'cpu' ? '%' : ev.kind === 'network' ? ' Mbps' : ' MB/s'}
                        </span>
                      )}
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
    </Card>
  );
}
