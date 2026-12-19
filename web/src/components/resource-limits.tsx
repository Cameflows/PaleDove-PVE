import { CPU_PRIORITY_MAX, isVmType, type InstanceType, type PlanDTO, type ProtectionState } from '../shared/index';
import { ProtectionCards, protectionForm, protectionPayload } from './resource-protection';
import { FormField, Input, InputGroup } from '@/components/ui/input';
import { Select } from '@/components/ui/select';
import { useI18n, type MessageKey } from '@/i18n';

/** 磁盘限制的单位：速率（MB/s）或 IOPS，每个方向二选一 */
export type DiskUnit = 'MB' | 'IOPS';

/** 性能限制字段（套餐、管理员创建实例、实例管理共用），表单中均为字符串，留空表示不限 / 默认 */
export interface LimitForm {
  protection: ReturnType<typeof protectionForm>;
  cpuAllowance: string;
  cpuPriority: string;
  processLimit: string;
  diskRead: string;
  diskReadUnit: DiskUnit;
  diskWrite: string;
  diskWriteUnit: DiskUnit;
}

type LimitSource = Pick<PlanDTO, 'resourceProtection' | 'cpuAllowance' | 'cpuPriority' | 'processLimit' | 'diskRead' | 'diskWrite' | 'diskReadIops' | 'diskWriteIops'>;

const str = (v: number | null | undefined) => (v ? String(v) : '');

/** 一个方向的磁盘限制：设置了 IOPS 时按 IOPS，否则按速率 */
const disk = (mb: number | undefined, iops: number | undefined): [string, DiskUnit] => (iops ? [String(iops), 'IOPS'] : [str(mb), 'MB']);

export function limitForm(src?: Partial<LimitSource> | null): LimitForm {
  const [diskRead, diskReadUnit] = disk(src?.diskRead, src?.diskReadIops);
  const [diskWrite, diskWriteUnit] = disk(src?.diskWrite, src?.diskWriteIops);
  return {
    protection: protectionForm(src?.resourceProtection),
    cpuAllowance: str(src?.cpuAllowance),
    // 优先级 0 是有效值
    cpuPriority: src?.cpuPriority === null || src?.cpuPriority === undefined ? '' : String(src.cpuPriority),
    processLimit: str(src?.processLimit),
    diskRead,
    diskReadUnit,
    diskWrite,
    diskWriteUnit,
  };
}

/** 提交的值：留空为 null（不限 / 默认）或 0（磁盘不限）；虚拟机没有进程数限制；磁盘每个方向只提交所选单位的值 */
export function limitPayload(f: LimitForm, type: InstanceType) {
  const opt = (v: string) => (v.trim() === '' ? null : Number(v));
  const read = Number(f.diskRead) || 0;
  const write = Number(f.diskWrite) || 0;
  return {
    resourceProtection: protectionPayload(f.protection, isVmType(type)),
    cpuAllowance: opt(f.cpuAllowance),
    cpuPriority: opt(f.cpuPriority),
    processLimit: isVmType(type) ? null : opt(f.processLimit),
    diskRead: f.diskReadUnit === 'MB' ? read : 0,
    diskReadIops: f.diskReadUnit === 'IOPS' ? read : 0,
    diskWrite: f.diskWriteUnit === 'MB' ? write : 0,
    diskWriteIops: f.diskWriteUnit === 'IOPS' ? write : 0,
  };
}

/** 性能限制的输入项（不含外层网格）；hints 为 true 时显示每项的说明 */
export function LimitFields({ value, onChange, type, cores, hints = true, active }: { cores: string; active?: ProtectionState; value: LimitForm; onChange: (v: LimitForm) => void; type: InstanceType; hints?: boolean }) {
  const { t } = useI18n();
  const vm = isVmType(type);
  const pct = Number(value.cpuAllowance);
  const cpu = Number(cores);
  const limit = Number.isInteger(cpu) && cpu > 0 && Number.isInteger(pct) && pct > 0 && pct <= 100
    ? cpu * pct / 100 : null;
  const weight = Math.max(1, Number(value.cpuPriority || 10) * 10);
  const invalid = vm && limit !== null && limit > 128;
  const units = [
    { value: 'MB' as const, label: 'MB/s', description: t('limits.unitMbDesc') },
    { value: 'IOPS' as const, label: 'IOPS', description: t('limits.unitIopsDesc') },
  ];
  const field = (k: 'cpuAllowance' | 'cpuPriority', label: MessageKey, unit: string, desc: MessageKey, opts: { min?: number; max?: number; placeholder?: string } = {}) => (
    <FormField key={k} label={t(label)} description={hints ? t(desc) : undefined}>
      <InputGroup
        type="number"
        aria-label={t(label)}
        aria-invalid={k === 'cpuAllowance' && invalid || undefined}
        min={opts.min ?? 0}
        max={opts.max}
        value={value[k]}
        onChange={(e) => onChange({ ...value, [k]: e.target.value })}
        suffix={unit}
        placeholder={opts.placeholder ?? t('common.unlimited')}
      />
    </FormField>
  );
  // 磁盘读 / 写：数值 + 单位下拉（速率与 IOPS 二选一）
  const diskField = (k: 'diskRead' | 'diskWrite', label: MessageKey) => {
    const unitKey = k === 'diskRead' ? 'diskReadUnit' : 'diskWriteUnit';
    return (
      <FormField key={k} label={t(label)} description={hints ? t('limits.diskHint') : undefined}>
        <div className="flex gap-1.5">
          <Input type="number" min={0} value={value[k]} onChange={(e) => onChange({ ...value, [k]: e.target.value })} placeholder={t('common.unlimited')} className="min-w-0 flex-1" />
          <Select value={value[unitKey]} onChange={(u) => onChange({ ...value, [unitKey]: u })} options={units} className="w-24 shrink-0" aria-label={t('limits.diskUnit')} />
        </div>
      </FormField>
    );
  };
  return (
    <>
      {field('cpuAllowance', 'plans.cpuAllowance', '%', 'plans.cpuAllowanceHint', { min: 1, max: 100 })}
      {field('cpuPriority', 'limits.cpuPriority', `/ ${CPU_PRIORITY_MAX}`, 'limits.cpuPriorityHint', { max: CPU_PRIORITY_MAX, placeholder: t('limits.default') })}
      {vm && diskField('diskRead', 'limits.diskReadLimit')}
      {vm && diskField('diskWrite', 'limits.diskWriteLimit')}
      <div className="col-span-full space-y-1 text-xs text-fg-3" aria-live="polite">
        <p className={invalid ? 'text-danger-text' : undefined}>
          {invalid ? t('limits.maxKvm') : t('limits.nativeCpu', {
            limit: value.cpuAllowance === '' ? t('common.unlimited') : (limit ?? '—'),
            weight: Number.isInteger(weight) && weight <= 100 && Number(value.cpuPriority) >= 0 ? weight : '—',
          })}
        </p>
        {!hints && <p>{t('plans.cpuAllowanceHint')}</p>}
      </div>
      {!vm && <p className="col-span-full text-xs text-fg-3">{t('limits.lxcHint')}</p>}
      <ProtectionCards
        value={value.protection}
        vm={vm}
        active={active}
        onChange={(protection) => onChange({ ...value, protection })}
      />
    </>
  );
}
