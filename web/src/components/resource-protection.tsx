import { HardDrive, Radio, Shield } from 'lucide-react';
import type { ProtectionKind, ProtectionRule, ProtectionState, ResourceProtection } from '../shared/index';
import { Input } from '@/components/ui/input';
import { Select } from '@/components/ui/select';
import { useI18n } from '@/i18n';
import { dayjs } from '@/lib/format';

const cards = [
  { key: 'cpu', icon: Shield, color: 'text-amber-500', unit: '%', limit: 20, minutes: 5 },
  { key: 'disk', icon: HardDrive, color: 'text-fg-3', unit: 'MB/s', limit: 5, minutes: 5 },
  { key: 'network', icon: Radio, color: 'text-blue-500', unit: 'Mbps', limit: 10, minutes: 10 },
] as const;

type NumericField = Exclude<keyof ProtectionRule, 'enabled'>;
type RuleForm = Record<NumericField, string> & { enabled: boolean };
type ProtectionForm = Record<ProtectionKind, RuleForm>;

export function protectionForm(src?: ResourceProtection | null): ProtectionForm {
  return Object.fromEntries(cards.map(({ key, minutes, limit }) => {
    const rule = src?.[key];
    return [key, {
      enabled: rule?.enabled ?? false,
      threshold: String(rule?.threshold ?? 90),
      durationMinutes: String(rule?.durationMinutes ?? minutes),
      limit: String(rule?.limit ?? limit),
      recoveryMinutes: String(rule?.recoveryMinutes ?? 30),
    }];
  })) as ProtectionForm;
}

export function protectionPayload(form: ProtectionForm, vm: boolean): ResourceProtection {
  const defaults = protectionForm();
  const toRule = (key: ProtectionKind): ProtectionRule => {
    const f = form[key];
    const enabled = f.enabled && (key !== 'disk' || vm);
    const num = (k: NumericField, max = 2147483647) => {
      const n = Number(f[k]);
      return enabled || (Number.isInteger(n) && n > 0 && n <= max) ? n : Number(defaults[key][k]);
    };
    return {
      enabled,
      threshold: num('threshold', 100),
      durationMinutes: num('durationMinutes', 10080),
      limit: num('limit', key === 'cpu' ? 100 : undefined),
      recoveryMinutes: num('recoveryMinutes', 10080),
    };
  };
  return { cpu: toRule('cpu'), disk: toRule('disk'), network: toRule('network') };
}

interface Props {
  value: ProtectionForm;
  onChange: (next: ProtectionForm) => void;
  vm: boolean;
  active?: ProtectionState;
}

export function ProtectionCards({ value, vm, onChange, active }: Props) {
  const { t } = useI18n();
  return (
    <div className="col-span-full grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,21rem),1fr))] gap-2">
      {cards.map(({ key, unit, icon: Icon, color }) => {
        const title = t(`protection.${key}`);
        const f = value[key];
        const unavailable = key === 'disk' && !vm;
        const enabled = f.enabled && !unavailable;
        const cap = active?.[key];
        const change = (patch: Partial<RuleForm>) => onChange({ ...value, [key]: { ...f, ...patch } });
        const field = (k: NumericField, max?: number) => (
          <Input
            aria-label={`${title} · ${t(`protection.${k}`)}${k === 'limit' ? ' ' + unit : ''}`}
            type="number"
            inputMode="numeric"
            min={1}
            max={max}
            step={1}
            required={enabled}
            disabled={!enabled}
            value={f[k]}
            onChange={(e) => change({ [k]: e.target.value })}
            className="h-7 w-10 bg-surface-2 px-0.5 text-center text-xs tabular-nums [appearance:textfield] disabled:text-fg-3 [&::-webkit-inner-spin-button]:appearance-none"
            style={f[k].length > 4 ? { width: `${f[k].length + 1}ch` } : undefined}
          />
        );
        return (
          <section key={key} aria-label={title} className="min-w-0 rounded-lg border border-line bg-surface p-2.5">
            <div className="flex flex-wrap items-center justify-between gap-1.5">
              <h4 className="flex items-center gap-1.5 text-xs font-semibold text-fg">
                <Icon className={`size-3.5 ${color}`} aria-hidden />{title}
              </h4>
              <Select
                aria-label={title}
                className="h-7 w-auto bg-surface-2 px-2 text-xs"
                value={enabled ? 'on' : 'off'}
                disabled={unavailable}
                options={[{ value: 'off', label: t('protection.off') }, { value: 'on', label: t(`protection.${key}Action`) }]}
                onChange={(v) => change({ enabled: v === 'on' })}
              />
            </div>
            <div className="mt-2 flex flex-wrap items-center gap-x-1 gap-y-1 text-[11px] text-fg-3">
              <span className="inline-flex items-center gap-0.5">{t('protection.threshold')}{field('threshold', 100)}%</span>
              <span className="inline-flex items-center gap-0.5">{field('durationMinutes', 10080)}{t('protection.after')}</span>
              <span className="inline-flex items-center gap-0.5">{t('protection.limit')}{field('limit', key === 'cpu' ? 100 : undefined)}{unit}</span>
              <span className="inline-flex items-center gap-0.5">{field('recoveryMinutes', 10080)}{t('protection.restore')}</span>
            </div>
            {(enabled || unavailable) && <p className="mt-2 text-xs leading-relaxed text-fg-3">{unavailable ? t('protection.kvmOnly') : t(`protection.${key}Hint`)}</p>}
            {cap && (
              <p className="mt-2 text-xs font-medium text-amber-600 dark:text-amber-400">
                {cap.until > Date.now()
                  ? t('protection.active', { limit: `${cap.limit} ${unit}`, time: dayjs(cap.until).format('MM-DD HH:mm') })
                  : t('protection.pending')}
              </p>
            )}
          </section>
        );
      })}
    </div>
  );
}
