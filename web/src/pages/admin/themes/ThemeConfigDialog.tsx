import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useMemo, useState } from 'react';
import {
  defaultManagedFieldValue,
  isThemeResourceField,
  parseThemeResourceIds,
  parseThemeSelectOptions,
  resolveThemeText,
  type AdminThemesDTO,
  type AdminThemeSettingsDTO,
  type ThemeItemDTO,
  type ThemeManagedField,
  type ThemeResourceItem,
} from '../../../shared/index';
import { Button } from '@/components/ui/button';
import { Modal } from '@/components/ui/dialog';
import { Input, Textarea } from '@/components/ui/input';
import { ErrorState, FormRow, PageLoading, Switch } from '@/components/ui/misc';
import { MultiSelect, Select } from '@/components/ui/select';
import { useI18n } from '@/i18n';
import { api } from '@/lib/api';
import { toast } from '@/lib/toast';

/** 过滤 textbox 中的脚本与事件属性，仅保留安全的排版标签 */
function sanitizeTextboxHtml(raw: string): string {
  if (typeof DOMParser === 'undefined') return '';
  const doc = new DOMParser().parseFromString(raw, 'text/html');
  for (const bad of doc.querySelectorAll('script, iframe, object, embed, form, meta, link, style, base')) {
    bad.remove();
  }
  for (const el of doc.body.querySelectorAll('*')) {
    for (const attr of [...el.attributes]) {
      const name = attr.name.toLowerCase();
      const val = attr.value.trim().toLowerCase();
      if (name.startsWith('on') || ((name === 'href' || name === 'src') && (val.startsWith('javascript:') || val.startsWith('data:text/html')))) {
        el.removeAttribute(attr.name);
      }
    }
    if (el.tagName === 'A') {
      el.setAttribute('target', '_blank');
      el.setAttribute('rel', 'noopener noreferrer');
    }
  }
  return doc.body.innerHTML;
}

function summarizeResourceNames(ids: number[], list: ThemeResourceItem[]): string {
  if (!ids.length) return '';
  const map = new Map(list.map((r) => [r.id, r.name]));
  const joined = ids
    .map((id) => map.get(id) ?? `#${id}`)
    .join(', ');
  return joined.length > 50 ? `${joined.slice(0, 50)}...` : joined;
}

export function ThemeConfigDialog({
  theme,
  resources,
  open,
  onOpenChange,
}: {
  theme: ThemeItemDTO | null;
  resources: AdminThemesDTO['resources'];
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t, locale } = useI18n();
  const qc = useQueryClient();
  const short = theme?.short ?? '';
  const cfgType = theme?.configuration?.type ?? 'managed';

  const settingsQuery = useQuery({
    queryKey: ['admin-theme-settings', short],
    queryFn: () => api.get<AdminThemeSettingsDTO>(`/admin/themes/${encodeURIComponent(short)}/settings`),
    enabled: open && !!theme && !theme.builtin && cfgType === 'managed',
  });

  const [values, setValues] = useState<Record<string, unknown>>({});
  useEffect(() => {
    if (settingsQuery.data?.values) setValues(settingsQuery.data.values);
  }, [settingsQuery.data]);

  const save = useMutation({
    mutationFn: (payload: Record<string, unknown>) =>
      api.put<AdminThemeSettingsDTO>(`/admin/themes/${encodeURIComponent(short)}/settings`, payload),
    onSuccess: (saved) => {
      qc.setQueryData(['admin-theme-settings', short], saved);
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      void qc.invalidateQueries({ queryKey: ['public-config'] });
      toast.success(t('adminSettings.saved'));
      onOpenChange(false);
    },
    onError: (err) => toast.fromError(err),
  });

  const titleText = useMemo(() => {
    if (!theme) return '';
    const customTitle = resolveThemeText(theme.configuration?.name, locale);
    const themeName = resolveThemeText(theme.name, locale) || theme.short;
    return customTitle || `${themeName} · ${t('themeAdmin.configBtn')}`;
  }, [theme, locale, t]);

  const fields = useMemo<ThemeManagedField[]>(() => {
    const raw = settingsQuery.data?.configuration?.data ?? theme?.configuration?.data;
    return Array.isArray(raw) ? raw : [];
  }, [settingsQuery.data, theme]);

  const sections = useMemo(
    () =>
      fields
        .map((f, idx) => (f.type === 'title' ? { id: `theme-sec-${idx}`, label: resolveThemeText(f.name, locale) } : null))
        .filter((x): x is { id: string; label: string } => !!x && !!x.label),
    [fields, locale],
  );

  const setField = (key: string, val: unknown) => setValues((prev) => ({ ...prev, [key]: val }));

  const renderManagedField = (field: ThemeManagedField, idx: number) => {
    const label = resolveThemeText(field.name, locale);
    const help = resolveThemeText(field.help, locale);

    if (field.type === 'title') {
      return (
        <h4
          key={`title-${idx}`}
          id={`theme-sec-${idx}`}
          className="border-b border-line pt-4 pb-2 text-sm font-semibold text-fg first:pt-0"
        >
          {label}
        </h4>
      );
    }

    if (field.type === 'textbox') {
      return (
        <div
          key={`textbox-${idx}`}
          className="my-2 rounded-lg border border-line bg-surface-2 px-3.5 py-2.5 text-xs leading-relaxed text-fg-2 [&_a]:underline [&_code]:rounded [&_code]:bg-surface-3 [&_code]:px-1 [&_code]:font-mono"
          dangerouslySetInnerHTML={{ __html: sanitizeTextboxHtml(label) }}
        />
      );
    }

    const key = field.key;
    if (!key) return null;
    const current = Object.hasOwn(values, key) ? values[key] : defaultManagedFieldValue(field, true);

    if (field.type === 'switch') {
      return (
        <FormRow key={key} label={label} hint={help || undefined}>
          <Switch checked={Boolean(current)} onCheckedChange={(checked) => setField(key, checked)} />
        </FormRow>
      );
    }

    if (field.type === 'select') {
      const opts = parseThemeSelectOptions(field.options);
      return (
        <FormRow key={key} label={label} hint={help || undefined} required={field.required}>
          <Select<string>
            className="max-w-sm"
            value={String(current ?? opts[0] ?? '')}
            onChange={(v) => setField(key, v)}
            options={opts.map((opt) => ({ value: opt, label: opt }))}
            aria-label={label}
          />
        </FormRow>
      );
    }

    if (field.type === 'number') {
      return (
        <FormRow key={key} label={label} hint={help || undefined} required={field.required}>
          <Input
            type="number"
            className="max-w-44"
            value={String(current ?? 0)}
            onChange={(e) => setField(key, e.target.value === '' ? 0 : Number(e.target.value))}
          />
        </FormRow>
      );
    }

    if (field.type === 'color') {
      const colorStr = String(current ?? '');
      const pickerVal = /^#[0-9a-fA-F]{6}$/.test(colorStr) ? colorStr : '#2563eb';
      return (
        <FormRow key={key} label={label} hint={help || undefined} required={field.required}>
          <div className="flex items-center gap-2">
            <input
              type="color"
              value={pickerVal}
              onChange={(e) => setField(key, e.target.value)}
              aria-label={label}
              className="h-8.5 w-10 cursor-pointer rounded-md border border-line bg-surface p-1"
            />
            <Input
              className="max-w-40 font-mono text-xs"
              value={colorStr}
              placeholder="#2563eb"
              onChange={(e) => setField(key, e.target.value)}
            />
          </div>
        </FormRow>
      );
    }

    if (field.type === 'richtext') {
      return (
        <FormRow key={key} label={label} hint={help || undefined} required={field.required}>
          <Textarea
            rows={4}
            className="font-mono text-xs"
            value={String(current ?? '')}
            onChange={(e) => setField(key, e.target.value)}
          />
        </FormRow>
      );
    }

    if (isThemeResourceField(field.type)) {
      const selectedIds = parseThemeResourceIds(current);
      const resourceList = resources[field.type];
      const summary = summarizeResourceNames(selectedIds, resourceList);
      return (
        <FormRow key={key} label={label} hint={help || undefined} required={field.required}>
          <div className="max-w-md space-y-1.5">
            <MultiSelect<number>
              value={selectedIds}
              onChange={(ids) => setField(key, JSON.stringify(ids))}
              options={resourceList.map((item) => ({
                value: item.id,
                label: item.name,
                description: item.subtitle,
              }))}
              placeholder={t(`themeAdmin.pick.${field.type}`)}
              aria-label={label}
            />
            {summary && <p className="text-xs text-fg-3">{summary}</p>}
          </div>
        </FormRow>
      );
    }

    return (
      <FormRow key={key} label={label} hint={help || undefined} required={field.required}>
        <Input
          className="max-w-md"
          value={String(current ?? '')}
          onChange={(e) => setField(key, e.target.value)}
        />
      </FormRow>
    );
  };

  return (
    <Modal
      open={open}
      onOpenChange={onOpenChange}
      title={titleText}
      description={theme ? `${theme.short}${theme.version && theme.version !== 'builtin' ? ` · v${theme.version}` : ''}` : undefined}
      size={cfgType === 'raw' ? '2xl' : 'xl'}
      footer={
        cfgType === 'managed' ? (
          <>
            <Button onClick={() => onOpenChange(false)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={save.isPending} onClick={() => save.mutate(values)}>
              {t('common.save')}
            </Button>
          </>
        ) : (
          <Button onClick={() => onOpenChange(false)}>{t('common.close')}</Button>
        )
      }
    >
      {cfgType === 'raw' && theme ? (
        <iframe
          src={`/api/admin/themes/${encodeURIComponent(theme.short)}/raw`}
          title={titleText}
          className="h-[70dvh] w-full rounded-lg border border-line bg-bg"
        />
      ) : settingsQuery.isLoading ? (
        <PageLoading />
      ) : settingsQuery.error ? (
        <ErrorState error={settingsQuery.error} onRetry={() => void settingsQuery.refetch()} />
      ) : fields.length === 0 ? (
        <p className="py-6 text-center text-sm text-fg-3">{t('themeAdmin.emptyConfig')}</p>
      ) : (
        <div>
          {sections.length > 1 && (
            <div className="mb-4 flex flex-wrap gap-1.5 border-b border-line pb-3">
              {sections.map((sec) => (
                <button
                  key={sec.id}
                  type="button"
                  onClick={() => document.getElementById(sec.id)?.scrollIntoView({ behavior: 'smooth', block: 'start' })}
                  className="rounded-md bg-surface-2 px-2.5 py-1 text-xs font-medium text-fg-2 transition-colors hover:bg-surface-3 hover:text-fg"
                >
                  {sec.label}
                </button>
              ))}
            </div>
          )}
          <div className="divide-y divide-line/60">{fields.map((field, idx) => renderManagedField(field, idx))}</div>
        </div>
      )}
    </Modal>
  );
}
