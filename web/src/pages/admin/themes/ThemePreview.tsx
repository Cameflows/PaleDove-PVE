import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Check, Monitor, RotateCcw, Smartphone } from 'lucide-react';
import { useEffect, useState } from 'react';
import { resolveThemeText, THEME_AREAS, type AdminThemesDTO, type BuiltinAppearance, type ThemeArea, type ThemeItemDTO } from '@/shared';
import { Button } from '@/components/ui/button';
import { Modal } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Card, CardBody, CardHeader, FormRow, Tag } from '@/components/ui/misc';
import { MultiSelect } from '@/components/ui/select';
import { TabBar } from '@/components/ui/tabs';
import { useI18n } from '@/i18n';
import { api } from '@/lib/api';
import { cn } from '@/lib/cn';
import { toast } from '@/lib/toast';

export function ThemePreview({ item, onClose }: { item: ThemeItemDTO; onClose: () => void }) {
  const { t, locale } = useI18n();
  const [area, setArea] = useState<ThemeArea>(item.areas[0] ?? 'public');
  const [mobile, setMobile] = useState(false);
  const [revision, setRevision] = useState(0);
  const title = resolveThemeText(item.name, locale) || item.short;

  return (
    <Modal open size="2xl" title={title} description={t('themeAdmin.previewHint')} onOpenChange={(open) => !open && onClose()}>
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <TabBar<ThemeArea> variant="pill" value={area} onChange={setArea}
          items={THEME_AREAS.map((a) => ({ value: a, label: t(`themeAdmin.area.${a}`) }))} />
        <div className="flex items-center gap-1">
          <Button size="icon-sm" aria-label={t('themeAdmin.desktop')} aria-pressed={!mobile} variant={mobile ? 'ghost' : 'soft'} onClick={() => setMobile(false)}><Monitor /></Button>
          <Button size="icon-sm" aria-label={t('themeAdmin.mobile')} aria-pressed={mobile} variant={mobile ? 'soft' : 'ghost'} onClick={() => setMobile(true)}><Smartphone /></Button>
          <Button size="icon-sm" aria-label={t('common.refresh')} variant="ghost" onClick={() => setRevision((r) => r + 1)}><RotateCcw /></Button>
        </div>
      </div>
      <div className="mb-3 flex flex-wrap items-center gap-2 text-xs text-fg-3">
        <Tag className="font-mono">{item.entries[area] || 'dist/index.html'}</Tag>
        {!item.areas.includes(area) && <Tag tone="warning">{t('themeAdmin.outside')}</Tag>}
        {item.routes.length > 0 && <span className="break-all">{t('themeAdmin.include')} {item.routes.join(', ')}</span>}
        {item.excludeRoutes.length > 0 && <span className="break-all">{t('themeAdmin.exclude')} {item.excludeRoutes.join(', ')}</span>}
      </div>
      <div className="overflow-hidden rounded-lg border border-line bg-surface-2">
        <iframe key={area + revision} title={title} sandbox="allow-scripts allow-same-origin"
          className={cn('mx-auto block h-[60dvh] w-full bg-bg', mobile && 'max-w-[390px] border-x border-line')}
          src={`/api/admin/themes/${encodeURIComponent(item.short)}/preview?area=${area}`} />
      </div>
    </Modal>
  );
}

const accents = ['', '#2563eb', '#7c3aed', '#be185d', '#c2410c', '#047857', '#0e7490'];
const defaults: BuiltinAppearance = { accent: '', radius: null, areas: [...THEME_AREAS] };

function initial(data: AdminThemesDTO): BuiltinAppearance {
  return data.appearance?.areas.length ? data.appearance : defaults;
}

export function ThemeAppearance({ data, onDirty }: { data: AdminThemesDTO; onDirty: (dirty: boolean) => void }) {
  const { t } = useI18n();
  const qc = useQueryClient();
  const [draft, setDraft] = useState(() => initial(data));
  const { radius, areas, accent } = draft;
  const dirty = JSON.stringify(initial(data)) !== JSON.stringify(draft);
  const valid = !accent || /^#[0-9a-f]{6}$/i.test(accent);
  const color = valid && accent ? accent : undefined;
  const channel = (i: number) => {
    const c = parseInt(color?.slice(i, i + 2) ?? '00', 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  const light = 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5) > 0.179;
  useEffect(() => onDirty(dirty), [dirty, onDirty]);

  const save = useMutation({
    mutationFn: () => api.put('/admin/themes/appearance', draft),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      void qc.invalidateQueries({ queryKey: ['public-config'] });
      toast.success(t('common.saved'));
    },
    onError: (err) => toast.fromError(err),
  });

  return (
    <Card>
      <CardHeader title={t('themeAdmin.appearance')} description={t('themeAdmin.appearanceHint')} />
      <CardBody>
        <div className="grid items-start gap-6 xl:grid-cols-[3fr_2fr]">
          <div className="min-w-0 divide-y divide-line">
            <FormRow label={t('themeAdmin.accent')}>
              <div className="flex flex-wrap gap-2">
                {accents.map((value) => (
                  <button type="button" key={value} aria-label={value || t('themeAdmin.auto')} aria-pressed={accent === value}
                    className={cn('grid size-7 cursor-pointer place-items-center rounded-full border border-line bg-fg text-bg', accent === value && 'ring-2 ring-focus ring-offset-2 ring-offset-surface')}
                    style={{ backgroundColor: value || undefined, color: value ? 'white' : undefined }}
                    onClick={() => setDraft({ ...draft, accent: value })}>
                    {accent === value && <Check className="size-4" />}
                  </button>
                ))}
              </div>
              <div className="mt-3 flex items-center gap-2">
                <input type="color" aria-label={t('themeAdmin.accent')} value={color || '#2563eb'}
                  className="h-9 w-10 cursor-pointer rounded-md border border-line bg-surface p-1"
                  onChange={(e) => setDraft({ ...draft, accent: e.target.value })} />
                <Input className="max-w-36 font-mono" aria-label="Hex" value={accent} aria-invalid={!valid} maxLength={7}
                  placeholder={t('themeAdmin.auto')} onChange={(e) => setDraft({ ...draft, accent: e.target.value })} />
              </div>
              {!valid && <p className="mt-1 text-xs text-danger-text">#RRGGBB</p>}
            </FormRow>
            <FormRow label={t('themeAdmin.radius')}>
              <div className="flex items-center gap-3">
                <input className="min-w-0 flex-1 accent-primary" type="range" min="0" max="20" value={radius ?? 6}
                  aria-label={t('themeAdmin.radius')} onChange={(e) => setDraft({ ...draft, radius: Number(e.target.value) })} />
                <span className="text-xs text-fg-3 tabular-nums">{radius ?? 6}px</span>
              </div>
            </FormRow>
            <FormRow label={t('themeAdmin.customAreasLabel')} hint={t('themeAdmin.customAreasHint')}>
              <MultiSelect<ThemeArea> value={areas} onChange={(value) => setDraft({ ...draft, areas: value })}
                options={THEME_AREAS.map((a) => ({ value: a, label: t(`themeAdmin.area.${a}`) }))} />
            </FormRow>
          </div>
          <div className="grid gap-3 rounded-xl bg-surface-2 p-4 sm:grid-cols-2 xl:grid-cols-1">
            {(['light', 'dark'] as const).map((mode) => {
              const dark = mode === 'dark';
              const borderRadius = radius ?? 6;
              const background = dark ? '#18181b' : '#ffffff';
              const text = dark ? '#fafafa' : '#18181b';
              return (
                <div key={mode} className="space-y-4 border border-line p-5 shadow-xs" style={{ borderRadius, background, color: text }}>
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-base font-semibold">PaleDove</span>
                    <span className="text-xs opacity-70">{t(`themeAdmin.${mode}`)}</span>
                  </div>
                  <div className="h-2 overflow-hidden rounded-full" style={{ background: text + '24' }}>
                    <div className="h-full w-2/3 rounded-full" style={{ background: color || text }} />
                  </div>
                  <div className="flex items-center gap-3 text-xs font-medium">
                    <span className="px-4 py-2" style={{ borderRadius, background: color || text, color: color ? (light ? '#000' : '#fff') : background }}>{t('common.save')}</span>
                    <span className="border px-4 py-2" style={{ borderRadius, borderColor: text + '40' }}>{t('common.cancel')}</span>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
        <div className="mt-5 flex flex-wrap items-center justify-end gap-2 border-t border-line pt-4">
          <Button className="mr-auto" variant="ghost" icon={<RotateCcw />} onClick={() => setDraft(defaults)}>{t('themeAdmin.defaults')}</Button>
          <Button disabled={!dirty} onClick={() => setDraft(initial(data))}>{t('common.cancel')}</Button>
          <Button variant="primary" loading={save.isPending} disabled={!valid || !dirty || !areas.length} onClick={() => save.mutate()}>{t('common.save')}</Button>
        </div>
      </CardBody>
    </Card>
  );
}
