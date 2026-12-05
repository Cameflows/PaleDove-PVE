import { useMutation } from '@tanstack/react-query';
import { ArrowRightLeft, CalendarClock, KeyRound, MemoryStick, Server, Store, Trash2 } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useNavigate } from 'react-router';
import { isVmType } from '../../shared/index';
import { Button } from '@/components/ui/button';
import { useConfirm } from '@/components/ui/confirm';
import { Modal } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Badge, Card, CardHeader, CodeBlock, Switch } from '@/components/ui/misc';
import { useInstanceApiPath, isBusy, useInvalidateInstance, useMarketLocked, type AnyInstance } from '@/hooks/instances';
import { useI18n } from '@/i18n';
import { api } from '@/lib/api';
import { cn } from '@/lib/cn';
import { daysLeft, daysLeftText, formatDate, formatMemory, formatMoney } from '@/lib/format';
import { useCurrency, usePublicConfig } from '@/lib/queries';
import { toast } from '@/lib/toast';
import { EgressCard } from './EgressCard';
import { TransferDialog } from './TransferDialog';

/** 操作行：左侧图标、标题与说明，右侧操作按钮 */
function ActionRow({
  icon,
  title,
  description,
  action,
  danger,
}: {
  icon: ReactNode;
  title: ReactNode;
  description?: ReactNode;
  action: ReactNode;
  danger?: boolean;
}) {
  return (
    <div className="flex flex-col gap-3 px-4 py-3.5 sm:flex-row sm:items-center sm:justify-between sm:gap-4 sm:px-5">
      <div className="flex min-w-0 items-start gap-3">
        <span
          className={cn(
            'mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-lg border [&>svg]:size-4',
            danger ? 'border-danger/20 bg-danger-soft text-danger-text' : 'border-line bg-surface-2 text-fg-3',
          )}
          aria-hidden
        >
          {icon}
        </span>
        <div className="min-w-0">
          <div className={cn('text-[13px] font-medium', danger ? 'text-danger-text' : 'text-fg')}>{title}</div>
          {description && <p className="mt-0.5 text-xs leading-relaxed text-fg-3">{description}</p>}
        </div>
      </div>
      <div className="shrink-0 sm:self-center">{action}</div>
    </div>
  );
}

/** 表单行：上下排布，标签与输入框层次清晰 */
function FormRow({ label, hint, children }: { label: ReactNode; hint?: ReactNode; children: ReactNode }) {
  return (
    <div className="px-4 py-3.5 sm:px-5">
      <div className="mb-2 text-[13px] font-medium text-fg">{label}</div>
      <div className="flex items-center gap-2">{children}</div>
      {hint && <p className="mt-1.5 text-xs leading-relaxed text-fg-3">{hint}</p>}
    </div>
  );
}

export default function SettingsTab({ inst, admin = false, onRenew }: { inst: AnyInstance; admin?: boolean; onRenew?: () => void }) {
  const instancePath = useInstanceApiPath(inst.id);
  const { t, L } = useI18n();
  const currency = useCurrency();
  const confirm = useConfirm();
  const navigate = useNavigate();
  const invalidate = useInvalidateInstance(inst.id);
  const [hostname, setHostname] = useState(inst.hostname);
  const [password, setPassword] = useState('');
  const [newPassword, setNewPassword] = useState<string | null>(null);
  const [transferOpen, setTransferOpen] = useState(false);
  const [confirmingAutoRenew, setConfirmingAutoRenew] = useState(false);
  const { data: market } = usePublicConfig();

  const deleted = inst.status === 'DELETED' || inst.status === 'DELETING';
  const notProvisioned = inst.status === 'CREATING';
  const renewUnavailable = deleted || notProvisioned;
  const locked = useMarketLocked(inst);
  const left = daysLeft(inst.expiresAt);
  const m = (value: string | number) => formatMoney(value, currency);

  const update = useMutation({
    mutationFn: (body: { hostname: string }) => api.patch(instancePath, body),
    onSuccess: () => {
      toast.success(t('common.saved'));
      invalidate();
    },
    onError: (e) => toast.fromError(e),
  });

  const autoRenew = useMutation({
    mutationFn: (enabled: boolean) => api.patch(instancePath, { autoRenew: enabled }),
    onSuccess: (_, enabled) => {
      toast.success(t(enabled ? 'settings.autoRenewOnDone' : 'settings.autoRenewOffDone'));
      invalidate();
    },
    onError: (e) => toast.fromError(e),
  });

  const remove = useMutation({
    mutationFn: () => api.delete(instancePath, { confirm: inst.hostname }),
    onSuccess: () => {
      toast.success(t('settings.deleteSubmitted'), t('settings.deleteSubmittedDesc'));
      invalidate();
      navigate(admin ? '/admin/instances' : '/console/instances');
    },
    onError: (e) => toast.fromError(e),
  });

  const resetPassword = useMutation({
    mutationFn: () => api.post<{ password: string }>(`${instancePath}/reset-password`, { password }),
    onSuccess: (r) => {
      setNewPassword(r.password);
      setPassword('');
      invalidate();
    },
    onError: (e) => toast.fromError(e),
  });

  // SWAP：套餐提供时（仅容器）用户可自行启用或关闭，立即生效
  const swap = useMutation({
    mutationFn: (enabled: boolean) => api.post(`${instancePath}/swap`, { enabled }),
    onSuccess: (_, enabled) => {
      toast.success(enabled ? t('swap.enabledDone') : t('swap.disabledDone'));
      invalidate();
    },
    onError: (e) => toast.fromError(e),
  });
  const hasSwap = !isVmType(inst.type) && inst.swap > 0;

  return (
    <div className="space-y-4">
      {/* 订阅与续费摘要卡：续费通过弹窗完成，页面仅保留关键信息与自动续费开关 */}
      {!admin && (
        <Card className="overflow-hidden">
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line px-4 py-3.5 sm:px-5">
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <CalendarClock className="size-4 shrink-0 text-fg-3" aria-hidden />
                <h3 className="text-[15px] font-semibold text-fg">{t('settings.section.subscription')}</h3>
                <Badge tone={left <= 0 ? 'danger' : left <= 7 ? 'warning' : 'success'} dot>
                  {daysLeftText(inst.expiresAt)}
                </Badge>
              </div>
              <p className="mt-1 text-xs text-fg-3">{t('settings.section.subscriptionDesc')}</p>
            </div>
            <Button variant="primary" size="sm" icon={<CalendarClock />} disabled={renewUnavailable} onClick={onRenew}>
              {t('settings.renew')}
            </Button>
          </div>

          <div className="grid divide-y divide-line border-b border-line bg-surface-2/35 sm:grid-cols-3 sm:divide-x sm:divide-y-0">
            <div className="px-4 py-3 sm:px-5">
              <div className="text-[11px] text-fg-3">{t('settings.currentPlan')}</div>
              <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[13px] font-medium text-fg">
                <span className="truncate">{inst.plan?.name ?? t('renewal.currentInstance')}</span>
                {inst.renewCoupon && (
                  <span className="rounded bg-success-soft px-1.5 py-0.5 font-mono text-[11px] font-medium text-success-text">{inst.renewCoupon.code}</span>
                )}
              </div>
            </div>
            <div className="px-4 py-3 sm:px-5">
              <div className="text-[11px] text-fg-3">{t('overview.renewPrice')}</div>
              <div className="tabular mt-1 text-[13px] font-semibold text-fg">
                {m(inst.renewPrice)} <span className="text-xs font-normal text-fg-3">/ {L.billingCycle[inst.billingCycle]}</span>
              </div>
            </div>
            <div className="px-4 py-3 sm:px-5">
              <div className="text-[11px] text-fg-3">{t('renewal.currentExpiry')}</div>
              <div className={cn('tabular mt-1 text-[13px] font-medium', left <= 0 ? 'text-danger-text' : 'text-fg')}>{formatDate(inst.expiresAt)}</div>
            </div>
          </div>

          <div className="flex items-center justify-between gap-4 px-4 py-3.5 sm:px-5">
            <div className="min-w-0">
              <p className="text-[13px] font-medium text-fg">{t('settings.autoRenew')}</p>
              <p className="mt-0.5 text-xs leading-5 text-fg-3">
                {t('renewal.autoRenewHint', { amount: m(inst.renewPrice), cycle: L.billingCycle[inst.billingCycle] })}
              </p>
            </div>
            <Switch
              checked={inst.autoRenew}
              disabled={renewUnavailable || confirmingAutoRenew || autoRenew.isPending}
              label={<span className="sr-only">{t('settings.autoRenew')}</span>}
              onCheckedChange={async (enabled) => {
                setConfirmingAutoRenew(true);
                try {
                  const ok = await confirm(
                    enabled
                      ? {
                          title: t('settings.autoRenewOnTitle'),
                          description: t('settings.autoRenewOnDesc', { amount: m(inst.renewPrice), cycle: L.billingCycle[inst.billingCycle] }),
                          confirmText: t('settings.autoRenewOnConfirm'),
                        }
                      : {
                          title: t('settings.autoRenewOffTitle'),
                          description: t('settings.autoRenewOffDesc'),
                          confirmText: t('settings.autoRenewOffConfirm'),
                        },
                  );
                  if (ok) autoRenew.mutate(enabled);
                } finally {
                  setConfirmingAutoRenew(false);
                }
              }}
            />
          </div>
        </Card>
      )}

      {/* 核心设置两列：基础设置 | 流转与交易（管理员仅显示基础设置） */}
      <div className={cn('grid gap-4', !admin && 'lg:grid-cols-2')}>
        <Card className="flex flex-col overflow-hidden">
          <CardHeader title={t('settings.section.general')} description={t('settings.section.generalDesc')} />
          <div className="flex-1 divide-y divide-line">
            <FormRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Server className="size-3.5 text-fg-3" aria-hidden />
                  {t('store.hostname')}
                </span>
              }
              hint={t('settings.hostnameDesc')}
            >
              <form
                className="flex flex-1 gap-2"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (hostname !== inst.hostname) update.mutate({ hostname });
                }}
              >
                <Input value={hostname} onChange={(e) => setHostname(e.target.value.toLowerCase())} aria-label={t('store.hostname')} />
                <Button type="submit" loading={update.isPending && hostname !== inst.hostname} disabled={deleted || locked || !hostname || hostname === inst.hostname}>
                  {t('common.save')}
                </Button>
              </form>
            </FormRow>

            <FormRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <KeyRound className="size-3.5 text-fg-3" aria-hidden />
                  {t('overview.rootPassword')}
                </span>
              }
              hint={t('settings.resetPasswordDesc')}
            >
              <form
                className="flex flex-1 gap-2"
                onSubmit={async (e) => {
                  e.preventDefault();
                  const ok = await confirm({
                    title: t('settings.resetPasswordConfirm', { name: inst.hostname }),
                    description: password ? t('settings.resetPasswordConfirmDesc') : t('settings.resetPasswordConfirmDescAuto'),
                    confirmText: t('settings.reset'),
                    danger: true,
                  });
                  if (ok) resetPassword.mutate();
                }}
              >
                <Input
                  type="password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  placeholder={t('common.leaveEmptyToGenerate')}
                  autoComplete="new-password"
                  aria-label={t('reinstall.newPassword')}
                />
                <Button type="submit" loading={resetPassword.isPending} disabled={inst.status !== 'RUNNING' || isBusy(inst) || (!admin && !!inst.marketListing)}>
                  {t('settings.reset')}
                </Button>
              </form>
            </FormRow>
          </div>
        </Card>

        {!admin && (
          <Card className="flex flex-col overflow-hidden">
            <CardHeader title={t('settings.section.lifecycle')} description={t('settings.section.lifecycleDesc')} />
            <div className="flex-1 divide-y divide-line">
              {market?.marketEnabled && (
                <ActionRow
                  icon={<Store />}
                  title={t('market.sellAction')}
                  description={inst.marketListing ? t('market.listedHint', { price: m(inst.marketListing.price) }) : t('market.sellActionHint')}
                  action={
                    <Button
                      size="sm"
                      icon={<Store />}
                      disabled={deleted || isBusy(inst)}
                      onClick={() => navigate(inst.marketListing ? '/console/marketplace/mine' : `/console/marketplace/mine?sell=${inst.id}`)}
                    >
                      {inst.marketListing ? t('market.manageListing') : t('market.sell')}
                    </Button>
                  }
                />
              )}
              <ActionRow
                icon={<ArrowRightLeft />}
                title={t('transfer.action')}
                description={t('transfer.hint')}
                action={
                  <Button size="sm" icon={<ArrowRightLeft />} disabled={deleted || isBusy(inst) || !!inst.marketListing} onClick={() => setTransferOpen(true)}>
                    {t('transfer.open')}
                  </Button>
                }
              />
            </div>
          </Card>
        )}
      </div>

      <EgressCard inst={inst} />

      {hasSwap && (
        <Card className="flex flex-wrap items-center justify-between gap-x-6 gap-y-3 px-4 py-3.5 sm:px-5">
          <div className="flex min-w-0 items-start gap-3">
            <span className="mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-lg border border-line bg-surface-2 text-fg-3" aria-hidden>
              <MemoryStick className="size-4" />
            </span>
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-sm font-semibold text-fg">SWAP</h3>
                <Badge tone={inst.swapEnabled ? 'success' : 'neutral'} dot>
                  {inst.swapEnabled ? t('swap.on') : t('swap.off')}
                </Badge>
                <span className="tabular text-xs text-fg-3">{t('swap.size', { size: formatMemory(inst.swap) })}</span>
              </div>
              <p className="mt-1 text-xs leading-relaxed text-fg-3">{t('swap.desc')}</p>
              <p className="mt-0.5 text-xs text-fg-3">{t('swap.keep')}</p>
            </div>
          </div>
          <Button
            size="sm"
            variant={inst.swapEnabled ? 'secondary' : 'primary'}
            loading={swap.isPending}
            disabled={deleted || isBusy(inst) || inst.status === 'SUSPENDED'}
            onClick={async () => {
              const enabled = !inst.swapEnabled;
              if (!enabled && !(await confirm({ title: t('swap.disableTitle'), description: t('swap.disableDesc'), confirmText: t('swap.disable') }))) return;
              swap.mutate(enabled);
            }}
          >
            {inst.swapEnabled ? t('swap.disable') : t('swap.enable')}
          </Button>
        </Card>
      )}

      {/* 危险区域独立分隔，避免与常规设置混在一起误触 */}
      {!admin && (
        <Card className="overflow-hidden border-danger/25">
          <div className="border-b border-danger/15 bg-danger-soft/30 px-4 py-3 sm:px-5">
            <h3 className="text-sm font-semibold text-danger-text">{t('settings.section.danger')}</h3>
            <p className="mt-0.5 text-xs text-fg-3">{t('settings.section.dangerDesc')}</p>
          </div>
          <ActionRow
            danger
            icon={<Trash2 />}
            title={t('settings.delete')}
            description={t('settings.deleteDesc')}
            action={
              <Button
                size="sm"
                variant="danger-ghost"
                className="border-danger/25 bg-danger-soft hover:not-disabled:bg-danger-soft hover:not-disabled:opacity-85"
                icon={<Trash2 />}
                loading={remove.isPending}
                disabled={deleted || !!inst.marketListing}
                onClick={async () => {
                  const ok = await confirm({
                    title: t('settings.deleteConfirm', { name: inst.hostname }),
                    description: t('settings.deleteConfirmDesc'),
                    danger: true,
                    confirmText: t('settings.deleteForever'),
                    requireText: inst.hostname,
                  });
                  if (ok) remove.mutate();
                }}
              >
                {t('settings.delete')}
              </Button>
            }
          />
        </Card>
      )}

      {!admin && <TransferDialog inst={inst} open={transferOpen} onClose={() => setTransferOpen(false)} />}

      <Modal
        open={!!newPassword}
        onOpenChange={(o) => !o && setNewPassword(null)}
        title={t('settings.passwordSubmitted')}
        description={t('settings.passwordSubmittedDesc')}
        footer={
          <Button variant="primary" onClick={() => setNewPassword(null)}>
            {t('reinstall.saved')}
          </Button>
        }
      >
        {newPassword && <CodeBlock value={newPassword} />}
      </Modal>
    </div>
  );
}
