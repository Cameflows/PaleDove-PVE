// 网络出口（智能分流）：宿主机开启智能分流时，NAT 实例可在宿主机配置的出口之间切换；
// 宿主机 Agent 约 10 秒内应用。WireGuard 出口为宿主机隧道（全协议，私钥不会下发到实例），SOCKS5 / HTTP 只转发 TCP。
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ChevronRight, Route } from 'lucide-react';
import { useState } from 'react';
import type { InstanceEgressDTO } from '../../shared/index';
import { CountryFlag, useCountryName } from '@/components/country';
import { EgressDetailModal, EgressServiceBadge, EgressTagBadge } from '@/components/egress-meta';
import { Badge, Card } from '@/components/ui/misc';
import { Select } from '@/components/ui/select';
import { useInstanceApiPath, type AnyInstance } from '@/hooks/instances';
import { useI18n } from '@/i18n';
import { api } from '@/lib/api';
import { toast } from '@/lib/toast';

/** 0 表示宿主机默认线路 */
const DIRECT = 0;

export function EgressCard({ inst }: { inst: AnyInstance }) {
  const { t } = useI18n();
  const countryName = useCountryName();
  const qc = useQueryClient();
  const path = useInstanceApiPath(inst.id);
  const key = ['instance-egress', inst.id];
  const [detailOpen, setDetailOpen] = useState(false);
  const q = useQuery({ queryKey: key, queryFn: () => api.get<InstanceEgressDTO>(`${path}/egress`), staleTime: 30_000 });
  const save = useMutation({
    mutationFn: (egressId: number | null) => api.put<InstanceEgressDTO>(`${path}/egress`, { egressId }),
    onSuccess: (d) => {
      qc.setQueryData(key, d);
      toast.success(t('egress.switched'), t('egress.switchedDesc'));
    },
    onError: (e) => toast.fromError(e),
  });
  const d = q.data;
  if (!d?.available) return null;
  const current = d.options.find((o) => o.id === d.current) ?? null;
  const hasMeta = d.options.some((o) => o.country || o.tags.length > 0 || o.services.length > 0);
  return (
    <>
      <Card className="px-4 py-3.5">
        <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-3">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <Route className="size-4 text-fg-3" />
              <h3 className="text-[15px] font-semibold text-fg">{t('egress.userTitle')}</h3>
              {current?.country && (
                <span className="inline-flex items-center gap-1 text-xs font-medium text-fg-2">
                  <CountryFlag code={current.country} />
                  {countryName(current.country)}
                </span>
              )}
              {current && current.ok !== null && (
                <Badge tone={current.ok ? 'success' : 'danger'} dot>
                  {current.ok ? t('egress.statusOk') : t('egress.statusDown')}
                </Badge>
              )}
              {hasMeta && (
                <button
                  type="button"
                  onClick={() => setDetailOpen(true)}
                  className="inline-flex items-center gap-0.5 text-xs font-medium text-success-text hover:underline"
                >
                  {t('egress.store.viewDetails')}
                  <ChevronRight className="size-3.5" />
                </button>
              )}
            </div>
            <p className="mt-1 max-w-xl text-xs leading-relaxed text-fg-3">{current?.type === 'WIREGUARD' || !current ? t('egress.userDescWg') : t('egress.userDescProxy')}</p>
          </div>
          <Select<number>
            className="w-full sm:w-72"
            aria-label={t('egress.userTitle')}
            value={d.current ?? DIRECT}
            disabled={save.isPending}
            onChange={(v) => save.mutate(v === DIRECT ? null : v)}
            options={[
              { value: DIRECT, label: t('egress.direct'), description: t('egress.directDesc') },
              ...d.options.map((o) => ({
                value: o.id,
                label: (
                  <span className="inline-flex min-w-0 items-center gap-1.5">
                    {o.country && <CountryFlag code={o.country} />}
                    <span className="truncate">
                      {o.country ? `${countryName(o.country)} · ${o.name}` : o.name}
                    </span>
                  </span>
                ),
                description: [
                  ...o.tags,
                  t(`egress.typeName.${o.type}`),
                  o.remark,
                  o.ok === false ? t('egress.statusDown') : null,
                ]
                  .filter(Boolean)
                  .join(' · '),
              })),
            ]}
          />
        </div>
        {current && (current.tags.length > 0 || current.services.length > 0) && (
          <div className="mt-3 flex flex-wrap items-center gap-1.5 border-t border-line pt-2.5">
            {current.tags.map((tag) => (
              <EgressTagBadge key={tag} tag={tag} />
            ))}
            {current.services.map((sid) => (
              <EgressServiceBadge key={sid} serviceId={sid} className="h-6 px-2 text-[11px]" />
            ))}
          </div>
        )}
      </Card>
      <EgressDetailModal open={detailOpen} onOpenChange={setDetailOpen} egresses={d.options} />
    </>
  );
}
