// 智能分流出口展示组件：预设属性标签、系统自带服务图标库及「服务与出口」详情弹窗。
import { AlertCircle, Globe, SlidersHorizontal } from 'lucide-react';
import { useEffect, useId, useMemo, useState, type ReactNode } from 'react';
import type { PublicEgressDTO } from '../shared/index';
import { CountryFlag, useCountryName } from '@/components/country';
import { Modal } from '@/components/ui/dialog';
import { useI18n, type MessageKey } from '@/i18n';
import { cn } from '@/lib/cn';

/** 后台可一键选用的常用出口属性标签 */
export const EGRESS_TAG_PRESETS = [
  '原生 IP',
  '广播 IP',
  '家宽',
  '动态 IP',
  '静态 IP',
  '双 ISP',
  '商宽',
  '流媒体解锁',
] as const;

export type EgressTagTone = 'success' | 'warning' | 'info' | 'neutral';

/** 按常见属性语义分配标签色调（在浅色与深色模式下均使用语义化令牌） */
export function egressTagTone(tag: string): EgressTagTone {
  const s = tag.trim().toLowerCase();
  if (s.includes('原生') || s.includes('家宽') || s.includes('住宅') || s.includes('双 isp') || s.includes('双isp') || s.includes('native') || s.includes('residential')) {
    return 'success';
  }
  if (s.includes('动态') || s.includes('dynamic') || s.includes('精品') || s.includes('优质')) {
    return 'warning';
  }
  if (s.includes('广播') || s.includes('静态') || s.includes('broadcast') || s.includes('static')) {
    return 'neutral';
  }
  return 'info';
}

const TAG_TONE_CLASS: Record<EgressTagTone, string> = {
  success: 'border-success/35 bg-success-soft text-success-text',
  warning: 'border-warning/40 bg-warning-soft text-warning-text',
  info: 'border-info-text/30 bg-info-soft text-info-text',
  neutral: 'border-line-strong bg-surface-2 text-fg-2',
};

export function EgressTagBadge({ tag, className }: { tag: string; className?: string }) {
  const tone = egressTagTone(tag);
  return (
    <span
      className={cn(
        'inline-flex h-6 shrink-0 items-center rounded border px-2 text-[11px] leading-none font-medium whitespace-nowrap',
        TAG_TONE_CLASS[tone],
        className,
      )}
    >
      {tag}
    </span>
  );
}

/** 轻量图标：产品卡片及横幅里的智能分流标志 */
export function EgressRoutingIcon({ className }: { className?: string }) {
  return <SlidersHorizontal className={cn('size-4 shrink-0 text-success-icon', className)} aria-hidden />;
}

// ───────────── 系统自带服务图标库（纯内联 SVG，零外链依赖） ─────────────

function ClaudeSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <g stroke="#D97757" strokeWidth="1.9" strokeLinecap="round">
        <line x1="12" y1="2.8" x2="12" y2="9.2" />
        <line x1="12" y1="14.8" x2="12" y2="21.2" />
        <line x1="2.8" y1="12" x2="9.2" y2="12" />
        <line x1="14.8" y1="12" x2="21.2" y2="12" />
        <line x1="5.5" y1="5.5" x2="9.9" y2="9.9" />
        <line x1="14.1" y1="14.1" x2="18.5" y2="18.5" />
        <line x1="18.5" y1="5.5" x2="14.1" y2="9.9" />
        <line x1="9.9" y1="14.1" x2="5.5" y2="18.5" />
      </g>
    </svg>
  );
}

function GeminiSvg() {
  const gradId = useId();
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <defs>
        <linearGradient id={gradId} x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stopColor="#4285F4" />
          <stop offset="50%" stopColor="#9B72CB" />
          <stop offset="100%" stopColor="#D96570" />
        </linearGradient>
      </defs>
      <path
        fill={`url(#${gradId})`}
        d="M12 2c.6 5.2 4.8 9.4 10 10-5.2.6-9.4 4.8-10 10-.6-5.2-4.8-9.4-10-10 5.2-.6 9.4-4.8 10-10Z"
      />
    </svg>
  );
}

function GooglePlaySvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <path fill="#4285F4" d="M3.6 2.5c-.3.3-.5.8-.5 1.4v16.2c0 .6.2 1.1.5 1.4l9.5-9.5-9.5-9.5Z" />
      <path fill="#34A853" d="M16.4 8.7 5.2 2.3c-.6-.3-1.2-.2-1.6.2l9.5 9.5 3.3-3.3Z" />
      <path fill="#EA4335" d="m13.1 12-9.5 9.5c.4.4 1 .5 1.6.2l11.2-6.4L13.1 12Z" />
      <path fill="#FBBC05" d="m16.4 15.3 3.8-2.2c.9-.5.9-1.7 0-2.2l-3.8-2.2-3.3 3.3 3.3 3.3Z" />
    </svg>
  );
}

function GoogleSearchSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <path fill="#4285F4" d="M23.5 12.27c0-.85-.08-1.67-.22-2.45H12v4.64h6.45a5.52 5.52 0 0 1-2.4 3.62v3h3.88c2.27-2.09 3.57-5.17 3.57-8.81Z" />
      <path fill="#34A853" d="M12 24c3.24 0 5.96-1.07 7.94-2.92l-3.88-3c-1.07.72-2.45 1.15-4.06 1.15-3.12 0-5.77-2.11-6.71-4.95H1.28v3.1A12 12 0 0 0 12 24Z" />
      <path fill="#FBBC05" d="M5.29 14.28A7.2 7.2 0 0 1 4.91 12c0-.79.14-1.56.38-2.28V6.62H1.28A12 12 0 0 0 0 12c0 1.94.46 3.77 1.28 5.38l4.01-3.1Z" />
      <path fill="#EA4335" d="M12 4.77c1.76 0 3.34.61 4.59 1.8l3.44-3.44C17.95 1.19 15.24 0 12 0A12 12 0 0 0 1.28 6.62l4.01 3.1C6.23 6.88 8.88 4.77 12 4.77Z" />
    </svg>
  );
}

function OpenAiSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <path
        fill="#10A37F"
        d="M21.2 10.1a5.7 5.7 0 0 0-.5-4.7 5.8 5.8 0 0 0-6.2-2.8A5.7 5.7 0 0 0 10.2.8 5.8 5.8 0 0 0 4.6 4.8a5.7 5.7 0 0 0-3.8 2.8 5.8 5.8 0 0 0 .7 6.8 5.7 5.7 0 0 0 .5 4.7 5.8 5.8 0 0 0 6.2 2.8 5.7 5.7 0 0 0 4.3 1.9 5.8 5.8 0 0 0 5.6-4 5.7 5.7 0 0 0 3.8-2.8 5.8 5.8 0 0 0-.7-6.9Zm-8.7 12a4.3 4.3 0 0 1-2.8-1l.1-.1 4.6-2.7a.8.8 0 0 0 .4-.7v-6.5l1.9 1.1a.1.1 0 0 1 .1.1v5.4a4.3 4.3 0 0 1-4.3 4.4Zm-9.3-4a4.3 4.3 0 0 1-.5-2.9l.1.1 4.6 2.7a.8.8 0 0 0 .8 0l5.6-3.2v2.3l-.1.1-4.6 2.7a4.3 4.3 0 0 1-5.9-1.8ZM2 8.2a4.3 4.3 0 0 1 2.2-1.9v5.5a.8.8 0 0 0 .4.7l5.6 3.2-1.9 1.1h-.1L3.6 14a4.3 4.3 0 0 1-1.6-5.8Zm16 3.7-5.6-3.2 1.9-1.1h.1l4.6 2.7a4.3 4.3 0 0 1-.6 7.8v-5.5a.8.8 0 0 0-.4-.7Zm1.9-2.9-.1-.1-4.6-2.7a.8.8 0 0 0-.8 0L8.8 9.4V7.1l.1-.1 4.6-2.7a4.3 4.3 0 0 1 6.4 4.7ZM8.1 13l-1.9-1.1-.1-.1V6.4a4.3 4.3 0 0 1 7.1-3.3l-.1.1-4.6 2.7a.8.8 0 0 0-.4.7V13Zm1.1-2.3 2.5-1.4 2.5 1.4v2.9L11.7 15l-2.5-1.4v-2.9Z"
      />
    </svg>
  );
}

function YouTubeSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <path
        fill="#FF0000"
        d="M23.5 6.2a3 3 0 0 0-2.1-2.1C19.5 3.6 12 3.6 12 3.6s-7.5 0-9.4.5A3 3 0 0 0 .5 6.2 31.3 31.3 0 0 0 0 12a31.3 31.3 0 0 0 .5 5.8 3 3 0 0 0 2.1 2.1c1.9.5 9.4.5 9.4.5s7.5 0 9.4-.5a3 3 0 0 0 2.1-2.1A31.3 31.3 0 0 0 24 12a31.3 31.3 0 0 0-.5-5.8Z"
      />
      <path fill="#FFFFFF" d="M9.6 15.6V8.4L15.8 12l-6.2 3.6Z" />
    </svg>
  );
}

function NetflixSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <rect x="2" y="2" width="20" height="20" rx="4" fill="#141414" />
      <path fill="#B20710" d="M7.5 5.2h3.1v13.6H7.5zM13.4 5.2h3.1v13.6h-3.1z" />
      <path fill="#E50914" d="M7.5 5.2h3.1l5.9 13.6h-3.1L7.5 5.2Z" />
    </svg>
  );
}

function DisneySvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <rect x="2" y="2" width="20" height="20" rx="5" fill="#113CCF" />
      <path stroke="#67E8F9" strokeWidth="1.5" fill="none" strokeLinecap="round" d="M5.5 11.2c3.2-3.4 9.8-3.4 13 0" />
      <text x="12" y="16.5" textAnchor="middle" fontSize="8.5" fontWeight="700" fill="#FFFFFF" fontFamily="sans-serif">
        D+
      </text>
    </svg>
  );
}

function TikTokSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <path fill="#25F4EE" d="M16.2 6.8a4.7 4.7 0 0 1-2.4-3.7h-2.5v11.6a2.6 2.6 0 1 1-1.8-2.5V9.6a5.1 5.1 0 1 0 4.3 5.1V8.8a7.1 7.1 0 0 0 4.2 1.4V7.7c-.7 0-1.3-.3-1.8-.9Z" transform="translate(-0.7 -0.5)" />
      <path fill="#FE2C55" d="M16.2 6.8a4.7 4.7 0 0 1-2.4-3.7h-2.5v11.6a2.6 2.6 0 1 1-1.8-2.5V9.6a5.1 5.1 0 1 0 4.3 5.1V8.8a7.1 7.1 0 0 0 4.2 1.4V7.7c-.7 0-1.3-.3-1.8-.9Z" transform="translate(0.7 0.5)" />
      <path fill="currentColor" d="M16.2 6.8a4.7 4.7 0 0 1-2.4-3.7h-2.5v11.6a2.6 2.6 0 1 1-1.8-2.5V9.6a5.1 5.1 0 1 0 4.3 5.1V8.8a7.1 7.1 0 0 0 4.2 1.4V7.7c-.7 0-1.3-.3-1.8-.9Z" />
    </svg>
  );
}

function SpotifySvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <circle cx="12" cy="12" r="10.5" fill="#1DB954" />
      <path fill="none" stroke="#FFFFFF" strokeWidth="1.8" strokeLinecap="round" d="M6.8 9.6c3.5-1 7.8-.7 10.6 1M7.8 12.8c2.9-.8 6.4-.5 8.8.9M8.6 15.8c2.3-.5 5.1-.3 7 .8" />
    </svg>
  );
}

function CopilotSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0 text-fg" fill="currentColor" aria-hidden>
      <path d="M12 2.5c-4.7 0-8.5 3.6-8.5 8.2 0 1.4.4 2.8 1 3.9-.3.7-.5 1.6-.5 2.4 0 1.7 1.3 3 3 3h10c1.7 0 3-1.3 3-3 0-.8-.2-1.7-.5-2.4.6-1.1 1-2.5 1-3.9 0-4.6-3.8-8.2-8.5-8.2Zm-3.2 9.2a1.6 1.6 0 1 1 0 3.2 1.6 1.6 0 0 1 0-3.2Zm6.4 0a1.6 1.6 0 1 1 0 3.2 1.6 1.6 0 0 1 0-3.2Z" />
    </svg>
  );
}

function XaiSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0 text-fg" aria-hidden>
      <circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" strokeWidth="2" />
      <path d="M6.5 17.5 18.5 5.5" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" />
    </svg>
  );
}

function AppleSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0 text-fg" fill="currentColor" aria-hidden>
      <path d="M16.8 12.6c0-2.1 1.7-3.1 1.8-3.2-1-1.4-2.5-1.6-3.1-1.6-1.3-.1-2.6.8-3.2.8-.7 0-1.7-.8-2.8-.7-1.4 0-2.8.8-3.5 2.1-1.5 2.6-.4 6.5 1.1 8.6.7 1 1.6 2.2 2.7 2.2 1.1 0 1.5-.7 2.8-.7 1.3 0 1.7.7 2.8.7 1.2 0 1.9-1.1 2.6-2.1.8-1.2 1.2-2.4 1.2-2.4-.1 0-2.4-.9-2.4-3.7ZM14.6 6.2c.6-.7 1-1.7.9-2.7-.9 0-1.9.6-2.5 1.3-.5.6-1 1.6-.9 2.6 1 .1 2-.5 2.5-1.2Z" />
    </svg>
  );
}

function BahamutSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <rect x="2" y="2" width="20" height="20" rx="5" fill="#00B4D8" />
      <path fill="#FFFFFF" d="M9.5 7.5 17 12l-7.5 4.5V7.5Z" />
    </svg>
  );
}

function DaznSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <rect x="2" y="2" width="20" height="20" rx="4" fill="#0F172A" />
      <text x="12" y="15.2" textAnchor="middle" fontSize="7.2" fontWeight="800" fill="#F8FAFC" fontFamily="sans-serif">
        DAZN
      </text>
    </svg>
  );
}

function SteamSvg() {
  return (
    <svg viewBox="0 0 24 24" className="size-4 shrink-0" aria-hidden>
      <circle cx="12" cy="12" r="10.5" fill="#1B2838" />
      <circle cx="14.8" cy="9.5" r="2.7" fill="none" stroke="#FFFFFF" strokeWidth="1.6" />
      <circle cx="8.6" cy="15.2" r="2.1" fill="none" stroke="#FFFFFF" strokeWidth="1.6" />
      <path stroke="#FFFFFF" strokeWidth="1.8" strokeLinecap="round" d="m10.3 13.8 2.8-2.5M2.6 13l4.2 1.6" />
    </svg>
  );
}

export interface EgressServiceSpec {
  id: string;
  labelKey: MessageKey;
  renderIcon: () => ReactNode;
}

/** 系统内置支持服务目录（后台点选与前台展示共用） */
export const EGRESS_SERVICES: readonly EgressServiceSpec[] = [
  { id: 'claude', labelKey: 'egress.service.claude', renderIcon: () => <ClaudeSvg /> },
  { id: 'gemini', labelKey: 'egress.service.gemini', renderIcon: () => <GeminiSvg /> },
  { id: 'google-play', labelKey: 'egress.service.googlePlay', renderIcon: () => <GooglePlaySvg /> },
  { id: 'google-search', labelKey: 'egress.service.googleSearch', renderIcon: () => <GoogleSearchSvg /> },
  { id: 'openai', labelKey: 'egress.service.openai', renderIcon: () => <OpenAiSvg /> },
  { id: 'youtube', labelKey: 'egress.service.youtube', renderIcon: () => <YouTubeSvg /> },
  { id: 'netflix', labelKey: 'egress.service.netflix', renderIcon: () => <NetflixSvg /> },
  { id: 'disney', labelKey: 'egress.service.disney', renderIcon: () => <DisneySvg /> },
  { id: 'tiktok', labelKey: 'egress.service.tiktok', renderIcon: () => <TikTokSvg /> },
  { id: 'spotify', labelKey: 'egress.service.spotify', renderIcon: () => <SpotifySvg /> },
  { id: 'copilot', labelKey: 'egress.service.copilot', renderIcon: () => <CopilotSvg /> },
  { id: 'xai', labelKey: 'egress.service.xai', renderIcon: () => <XaiSvg /> },
  { id: 'apple', labelKey: 'egress.service.apple', renderIcon: () => <AppleSvg /> },
  { id: 'bahamut', labelKey: 'egress.service.bahamut', renderIcon: () => <BahamutSvg /> },
  { id: 'dazn', labelKey: 'egress.service.dazn', renderIcon: () => <DaznSvg /> },
  { id: 'steam', labelKey: 'egress.service.steam', renderIcon: () => <SteamSvg /> },
] as const;

const SERVICE_MAP = new Map<string, EgressServiceSpec>(EGRESS_SERVICES.map((s) => [s.id, s]));

export function getEgressService(id: string): EgressServiceSpec | undefined {
  return SERVICE_MAP.get(id);
}

/** 单个支持服务徽章（图标 + 名称） */
export function EgressServiceBadge({ serviceId, className }: { serviceId: string; className?: string }) {
  const { t } = useI18n();
  const spec = getEgressService(serviceId);
  if (!spec) return null;
  return (
    <span
      className={cn(
        'inline-flex h-8 items-center gap-2 rounded-lg border border-line bg-surface-2/80 px-3 text-xs font-medium text-fg',
        className,
      )}
    >
      {spec.renderIcon()}
      <span className="whitespace-nowrap">{t(spec.labelKey)}</span>
    </span>
  );
}

/** 订购页 / 实例页通用的「智能分流 · 服务与出口」详情弹窗 */
export function EgressDetailModal({
  open,
  onOpenChange,
  egresses,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  egresses: PublicEgressDTO[];
}) {
  const { t } = useI18n();
  const countryName = useCountryName();
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [showDisclaimer, setShowDisclaimer] = useState(false);

  useEffect(() => {
    if (!open) return;
    setShowDisclaimer(false);
    if (!egresses.some((e) => e.id === selectedId)) {
      const preferred = egresses.find((e) => e.services.length > 0) ?? egresses[0] ?? null;
      setSelectedId(preferred?.id ?? null);
    }
  }, [open, egresses, selectedId]);

  const selected = useMemo(
    () => egresses.find((e) => e.id === selectedId) ?? egresses[0] ?? null,
    [egresses, selectedId],
  );
  const anyServices = useMemo(() => egresses.some((e) => e.services.length > 0), [egresses]);
  const visibleServices = selected?.services ?? [];

  return (
    <Modal open={open} onOpenChange={onOpenChange} size="md" title={t('egress.title')}>
      <div className="space-y-4">
        <div>
          <h4 className="mb-2.5 text-xs font-medium text-fg-3">{t('egress.store.regionsTitle')}</h4>
          <div className="space-y-2">
            {egresses.map((e) => {
              const active = selected?.id === e.id;
              const regionText = e.country ? countryName(e.country) : null;
              return (
                <button
                  key={e.id}
                  type="button"
                  onClick={() => setSelectedId(e.id)}
                  className={cn(
                    'flex w-full flex-wrap items-center justify-between gap-2.5 rounded-lg border px-3.5 py-2.5 text-left transition-colors',
                    active
                      ? 'border-success/55 bg-success-soft/45'
                      : 'border-line bg-surface hover:border-line-strong hover:bg-surface-2/60',
                  )}
                >
                  <span className="flex min-w-0 items-center gap-2.5">
                    {e.country ? (
                      <CountryFlag code={e.country} className="h-[15px] w-[22px] shrink-0 rounded-[2px]" />
                    ) : (
                      <Globe className="size-4 shrink-0 text-fg-3" aria-hidden />
                    )}
                    <span className="min-w-0">
                      <span className="flex flex-wrap items-baseline gap-x-2">
                        {regionText && <span className="text-sm font-semibold text-fg">{regionText}</span>}
                        <span className={cn('truncate text-[13px]', regionText ? 'text-fg-3' : 'font-semibold text-fg')}>
                          {e.name}
                        </span>
                      </span>
                      {e.remark && <span className="mt-0.5 block truncate text-[11px] text-fg-4">{e.remark}</span>}
                    </span>
                  </span>
                  {e.tags.length > 0 && (
                    <span className="flex flex-wrap items-center justify-end gap-1.5">
                      {e.tags.map((tag) => (
                        <EgressTagBadge key={tag} tag={tag} />
                      ))}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        </div>

        {anyServices && (
          <div className="border-t border-line pt-4">
            <div className="mb-2.5 flex items-center justify-between gap-2">
              <h4 className="text-xs font-medium text-fg-3">{t('egress.store.servicesTitle')}</h4>
              <button
                type="button"
                onClick={() => setShowDisclaimer((v) => !v)}
                className="inline-flex h-7 items-center gap-1 rounded-md border border-warning/40 bg-warning-soft/60 px-2.5 text-xs font-medium text-warning-text transition-colors hover:bg-warning-soft"
              >
                <AlertCircle className="size-3.5 shrink-0" />
                {t('egress.store.disclaimer')}
              </button>
            </div>
            {showDisclaimer && (
              <p className="mb-3 rounded-lg border border-warning/30 bg-warning-soft/50 px-3 py-2 text-xs leading-relaxed text-warning-text">
                {t('egress.store.disclaimerBody')}
              </p>
            )}
            {visibleServices.length > 0 ? (
              <div className="flex flex-wrap gap-2">
                {visibleServices.map((sid) => (
                  <EgressServiceBadge key={sid} serviceId={sid} />
                ))}
              </div>
            ) : (
              <p className="text-xs text-fg-4">{t('egress.store.noServicesForEgress')}</p>
            )}
          </div>
        )}
      </div>
    </Modal>
  );
}
