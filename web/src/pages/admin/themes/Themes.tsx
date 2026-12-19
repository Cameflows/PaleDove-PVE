import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Check, Code2, ExternalLink, Eye, FileArchive, Palette, RotateCcw, Settings2, Shield, Trash2, Upload } from 'lucide-react';
import { useEffect, useRef, useState, type DragEvent } from 'react';
import { useSearchParams } from 'react-router';
import {
  DEFAULT_THEME_SHORT,
  normalizeThemeRedirectPath,
  resolveThemeText,
  THEME_AREAS,
  THEME_CUSTOM_HTML_LIMIT,
  THEME_MAX_ZIP_BYTES,
  type ThemePackageInfo,
  type AdminThemesDTO,
  type ThemeArea,
  type ThemeItemDTO,
} from '../../../shared/index';
import { PageHeader } from '@/components/page';
import { Button } from '@/components/ui/button';
import { useConfirm } from '@/components/ui/confirm';
import { Modal } from '@/components/ui/dialog';
import { FormField, Input, Textarea } from '@/components/ui/input';
import { Alert, Badge, Card, CardBody, CardHeader, ErrorState, FormRow, PageLoading, Tag, Tooltip } from '@/components/ui/misc';
import { MultiSelect, Select } from '@/components/ui/select';
import { TabBar } from '@/components/ui/tabs';
import { useI18n } from '@/i18n';
import { api, errorText } from '@/lib/api';
import { isBuiltinBypass } from '@/lib/theme-handoff';
import { ThemeAppearance, ThemePreview } from './ThemePreview';
import { cn } from '@/lib/cn';
import { formatBytes } from '@/lib/format';
import { toast } from '@/lib/toast';
import { ThemeConfigDialog } from './ThemeConfigDialog';

type Tab = 'list' | 'appearance' | 'custom';

export default function AdminThemes() {
  const { t, locale } = useI18n();
  const qc = useQueryClient();
  const confirm = useConfirm();
  const [params, setParams] = useSearchParams();
  const current = params.get('tab');
  const tab: Tab = current === 'custom' || current === 'appearance' ? current : 'list';
  const [preview, setPreview] = useState<ThemeItemDTO | null>(null);
  const [dirty, setDirty] = useState(false);
  const changeTab = async (next: Tab) => {
    if (next === tab) return;
    if (dirty && !await confirm({ title: t('common.unsaved'), description: t('themeAdmin.discard'), danger: true })) return;
    setDirty(false);
    setParams(next === 'list' ? {} : { tab: next }, { replace: true });
  };
  useEffect(() => {
    if (!dirty) return;
    const guard = (e: BeforeUnloadEvent) => { e.preventDefault(); e.returnValue = true; };
    window.addEventListener('beforeunload', guard);
    return () => window.removeEventListener('beforeunload', guard);
  }, [dirty]);

  const [uploadOpen, setUploadOpen] = useState(false);
  const [configTarget, setConfigTarget] = useState<ThemeItemDTO | null>(null);
  const [activateTarget, setActivateTarget] = useState<ThemeItemDTO | null>(null);

  const q = useQuery({
    queryKey: ['admin-themes'],
    queryFn: () => api.get<AdminThemesDTO>('/admin/themes'),
  });

  const switchDefault = useMutation({
    mutationFn: () => api.put('/admin/themes/active', { short: DEFAULT_THEME_SHORT, areasOverride: null }),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      void qc.invalidateQueries({ queryKey: ['public-config'] });
      toast.success(t('themeAdmin.activated'));
    },
    onError: (err) => toast.fromError(err),
  });

  const uninstall = useMutation({
    mutationFn: (short: string) => api.delete(`/admin/themes/${encodeURIComponent(short)}`),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      toast.success(t('themeAdmin.deleted'));
    },
    onError: (err) => toast.fromError(err),
  });

  if (!q.data) {
    return q.error ? <ErrorState error={q.error} onRetry={() => void q.refetch()} /> : <PageLoading />;
  }

  const data = q.data;
  const activeItem = data.items.find((it) => it.short === data.active) ?? data.items[0] ?? null;

  const openThemeConfiguration = (item: ThemeItemDTO) => {
    if (!item.configuration) return;
    if (item.configuration.type === 'redirect') {
      const target = normalizeThemeRedirectPath(item.configuration.data);
      if (target) {
        window.location.assign(target);
      } else {
        toast.error(t('themeAdmin.invalidRedirect'));
      }
      return;
    }
    setConfigTarget(item);
  };

  const handleUninstall = async (item: ThemeItemDTO) => {
    const displayName = resolveThemeText(item.name, locale) || item.short;
    const ok = await confirm({
      title: t('themeAdmin.deleteConfirmTitle', { name: displayName }),
      description: t('themeAdmin.deleteConfirmDesc', { short: item.short }),
      confirmText: t('themeAdmin.uninstall'),
      danger: true,
    });
    if (ok) uninstall.mutate(item.short);
  };

  return (
    <div>
      <PageHeader
        title={t('themeAdmin.title')}
        description={t('themeAdmin.subtitle')}
        actions={
          <>
            {!isBuiltinBypass() && (
              <Button icon={<Shield />} onClick={() => window.location.assign('/__builtin/admin/themes')}>
                {t('themeAdmin.safeMode')}
              </Button>
            )}
            {activeItem?.configuration && (
              <Button icon={<Settings2 />} onClick={() => openThemeConfiguration(activeItem)}>
                {resolveThemeText(activeItem.configuration.name, locale) || t('themeAdmin.configureActive')}
              </Button>
            )}
            <Button variant="primary" icon={<Upload />} onClick={() => setUploadOpen(true)}>
              {t('themeAdmin.uploadBtn')}
            </Button>
          </>
        }
      />

      <TabBar<Tab>
        value={tab}
        onChange={(v) => void changeTab(v)}
        className="mb-4"
        items={[
          { value: 'list', label: t('themeAdmin.tab.list') },
          { value: 'appearance', label: t('themeAdmin.appearance') },
          { value: 'custom', label: t('themeAdmin.tab.custom') },
        ]}
      />

      <div key={tab} className="panel-enter">
        {tab === 'list' ? (
          <div className="space-y-4">
            {data.areaThemes.admin !== DEFAULT_THEME_SHORT && (
              <Alert tone="warning" title={t('themeAdmin.adminAreaNoticeTitle')}>
                {t('themeAdmin.adminAreaNoticeDesc')}
              </Alert>
            )}

            {data.items.length > 1 && <AreaAssignmentCard data={data} onDirty={setDirty} />}

            <div className="grid grid-cols-1 gap-3.5 sm:grid-cols-2 xl:grid-cols-3 2xl:grid-cols-4">
              {data.items.map((item) => (
                <ThemeCard
                  key={item.short}
                  item={item}
                  effectiveAreas={item.assignedAreas.length ? item.assignedAreas : item.areas}
                  hasOverride={item.active && !item.builtin && THEME_AREAS.some((a) => item.areas.includes(a) !== item.assignedAreas.includes(a))}
                  onPreview={() => item.builtin ? void changeTab('appearance') : setPreview(item)}
                  switching={switchDefault.isPending}
                  deleting={uninstall.isPending && uninstall.variables === item.short}
                  onActivate={async () => {
                    if (!item.builtin) return setActivateTarget(item);
                    if (await confirm({ title: t('themeAdmin.resetAreas'), description: t('themeAdmin.resetAreasDesc') })) {
                      switchDefault.mutate();
                    }
                  }}
                  onConfigure={() => openThemeConfiguration(item)}
                  onUninstall={() => void handleUninstall(item)}
                />
              ))}
            </div>
          </div>
        ) : tab === 'appearance' ? (
          <ThemeAppearance data={data} onDirty={setDirty} />
        ) : (
          <CustomHtmlCard data={data} onDirty={setDirty} />
        )}
      </div>

      {preview && <ThemePreview item={preview} onClose={() => setPreview(null)} />}
      <UploadThemeModal open={uploadOpen} onOpenChange={setUploadOpen} />

      <ActivateThemeModal
        item={activateTarget}
        assignments={data.areaThemes}
        open={!!activateTarget}
        onOpenChange={(open) => !open && setActivateTarget(null)}
      />

      <ThemeConfigDialog
        key={configTarget?.short}
        theme={configTarget}
        resources={data.resources}
        open={!!configTarget}
        onOpenChange={(open) => !open && setConfigTarget(null)}
      />
    </div>
  );
}

function ThemeCard({
  item,
  effectiveAreas,
  hasOverride,
  onPreview,
  switching,
  deleting,
  onActivate,
  onConfigure,
  onUninstall,
}: {
  item: ThemeItemDTO;
  effectiveAreas: ThemeArea[];
  hasOverride: boolean;
  onPreview: () => void;
  switching: boolean;
  deleting: boolean;
  onActivate: () => void;
  onConfigure: () => void;
  onUninstall: () => void;
}) {
  const { t, locale } = useI18n();
  const [imgFailed, setImgFailed] = useState(false);
  useEffect(() => setImgFailed(false), [item.previewUrl]);

  const title = resolveThemeText(item.name, locale) || item.short;
  const desc = resolveThemeText(item.description, locale);
  const author = resolveThemeText(item.author, locale);

  return (
    <Card className={cn('pd-theme-card flex flex-col overflow-hidden rounded-lg transition-colors', item.active && 'border-fg/30')}>
      <div className="relative h-32 w-full shrink-0 overflow-hidden border-b border-line bg-surface-2">
        {item.builtin ? (
          <div className="mx-auto mt-7 flex h-28 w-4/5 overflow-hidden rounded-t-lg border border-line bg-surface shadow-sm" aria-hidden>
            <div className="w-1/4 space-y-3 border-r border-line bg-surface-2 px-2 py-4">
              <div className="h-1.5 w-2/3 rounded bg-primary" />
              {[1, 2, 3].map((i) => <div key={i} className="h-1 rounded bg-line-strong" />)}
            </div>
            <div className="flex-1 space-y-3 p-3">
              <div className="flex justify-between"><div className="h-2 w-1/3 rounded bg-fg" /><div className="h-3 w-8 rounded bg-primary" /></div>
              <div className="flex gap-2">{[1, 2, 3].map((i) => <div key={i} className="h-7 flex-1 rounded border border-line bg-surface-2" />)}</div>
              <div className="h-1 w-3/4 rounded bg-line-strong" />
            </div>
          </div>
        ) : item.previewUrl && !imgFailed ? (
          <img
            src={item.previewUrl}
            alt={title}
            className="size-full object-cover"
            loading="lazy"
            onError={() => setImgFailed(true)}
          />
        ) : (
          <div className="flex size-full flex-col items-center justify-center gap-1.5 px-3 text-fg-3">
            <span className="flex size-8 items-center justify-center rounded-lg border border-line bg-surface text-fg-2">
              <Palette className="size-4" />
            </span>
            <span className="max-w-full truncate font-mono text-[11px] text-fg-4">{item.short}</span>
          </div>
        )}
        <div className="absolute top-2 left-2 flex flex-wrap items-center gap-1">
          {item.active && (
            <Badge tone="success" dot className="bg-surface/90 backdrop-blur-xs">
              {t('themeAdmin.activeBadge')}
            </Badge>
          )}
          {item.builtin && <Tag className="bg-surface/90 backdrop-blur-xs">{t('themeAdmin.builtinBadge')}</Tag>}
        </div>
        {item.version && item.version !== 'builtin' && (
          <div className="absolute top-2 right-2">
            <Tag className="bg-surface/90 font-mono backdrop-blur-xs">v{item.version}</Tag>
          </div>
        )}
      </div>

      <div className="flex flex-1 flex-col p-3.5">
        <div className="flex items-start justify-between gap-2">
          <div className="min-w-0">
            <h3 className="truncate text-sm font-semibold text-fg" title={title}>
              {title}
            </h3>
            <p className="mt-0.5 truncate font-mono text-[11px] text-fg-4">
              {item.short}
              {author ? ` · ${author}` : ''}
            </p>
          </div>
          {item.url && (
            <Tooltip content={t('themeAdmin.projectLink')}>
              <a
                href={item.url}
                target="_blank"
                rel="noopener noreferrer"
                aria-label={t('themeAdmin.projectLink')}
                className="flex size-6 shrink-0 items-center justify-center rounded text-fg-3 transition-colors hover:bg-surface-3 hover:text-fg"
              >
                <ExternalLink className="size-3.5" />
              </a>
            </Tooltip>
          )}
        </div>

        <p className="mt-1.5 line-clamp-2 text-xs leading-relaxed text-fg-3">
          {desc || t('themeAdmin.noDescription')}
        </p>

        <div className="mt-2.5 flex flex-wrap items-center gap-1">
          {effectiveAreas.map((area) => (
            <Tag key={area} tone={area === 'admin' && !item.builtin ? 'warning' : 'neutral'}>
              {t(`themeAdmin.area.${area}`)}
            </Tag>
          ))}
          {hasOverride && <Tag tone="primary">{t('themeAdmin.overrideBadge')}</Tag>}
          {item.routes.length > 0 && <Tag>{t('themeAdmin.routeCount', { n: item.routes.length })}</Tag>}
        </div>

        <div className="mt-auto flex flex-wrap items-center justify-between gap-1.5 pt-3">
          <div className="flex flex-wrap items-center gap-1.5">
            <Button size="sm" icon={item.builtin ? <Palette /> : <Eye />} onClick={onPreview}>
              {item.builtin ? t('themeAdmin.appearance') : t('themeAdmin.preview')}
            </Button>
            {item.active ? (
              <>
                <Button size="sm" variant="soft" disabled icon={<Check />}>
                  {t('themeAdmin.inUse')}
                </Button>
                {!item.builtin && (
                  <Button size="sm" variant="secondary" onClick={onActivate}>
                    {t('themeAdmin.scopeBtn')}
                  </Button>
                )}
              </>
            ) : (
              <Button size="sm" variant="primary" loading={switching && item.builtin} onClick={onActivate}>
                {item.builtin ? t('themeAdmin.resetAreas') : t('themeAdmin.activateBtn')}
              </Button>
            )}

            {item.configuration && (
              <Button size="sm" variant="secondary" icon={<Settings2 />} onClick={onConfigure}>
                {t('themeAdmin.configBtn')}
              </Button>
            )}
          </div>

          {!item.builtin && (
            item.active ? (
              <Tooltip content={t('themeAdmin.uninstallActiveHint')}>
                <span>
                  <Button size="icon-sm" variant="ghost" disabled aria-label={t('themeAdmin.uninstall')}>
                    <Trash2 />
                  </Button>
                </span>
              </Tooltip>
            ) : (
              <Tooltip content={t('themeAdmin.uninstall')}>
                <Button
                  size="icon-sm"
                  variant="danger-ghost"
                  loading={deleting}
                  onClick={onUninstall}
                  aria-label={t('themeAdmin.uninstall')}
                >
                  <Trash2 />
                </Button>
              </Tooltip>
            )
          )}
        </div>
      </div>
    </Card>
  );
}

function UploadThemeModal({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const { t, locale } = useI18n();
  const qc = useQueryClient();
  const inputRef = useRef<HTMLInputElement | null>(null);
  const inspect = useMutation({
    mutationFn: (selected: File) => {
      const form = new FormData();
      form.append('file', selected);
      return api.post<ThemePackageInfo>('/admin/themes/inspect', form);
    },
  });
  const info = inspect.data;
  const [file, setFile] = useState<File | null>(null);
  const [dragging, setDragging] = useState(false);

  useEffect(() => {
    if (!open) {
      setFile(null);
      setDragging(false);
      inspect.reset();
    }
  }, [open]);

  const upload = useMutation({
    mutationFn: async (selected: File) => {
      const form = new FormData();
      form.append('file', selected);
      const query = info?.revision ? '?expected=' + encodeURIComponent(info.revision) : '';
      return api.post<ThemeItemDTO>('/admin/themes/upload' + query, form);
    },
    onSuccess: (installed) => {
      qc.removeQueries({ queryKey: ['admin-theme-settings', installed.short] });
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      void qc.invalidateQueries({ queryKey: ['public-config'] });
      toast.success(t('themeAdmin.uploaded', { short: installed.short }));
      onOpenChange(false);
    },
    onError: (err) => toast.fromError(err),
  });

  const pickFile = (candidate: File | null | undefined) => {
    if (!candidate || upload.isPending) return;
    setFile(null);
    inspect.reset();
    if (inputRef.current) inputRef.current.value = '';
    if (!candidate.size || candidate.size > THEME_MAX_ZIP_BYTES) {
      toast.error(t('themeAdmin.zipLimitHint'));
      return;
    }
    if (!candidate.name.toLowerCase().endsWith('.zip')) {
      toast.error(t('themeAdmin.mustBeZip'));
      return;
    }
    setFile(candidate);
    inspect.mutate(candidate);
  };

  const onDrop = (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setDragging(false);
    pickFile(e.dataTransfer.files?.[0]);
  };

  return (
    <Modal
      open={open}
      onOpenChange={(open) => !upload.isPending && onOpenChange(open)}
      title={t('themeAdmin.uploadTitle')}
      description={t('themeAdmin.uploadDesc')}
      footer={
        <>
          <Button disabled={upload.isPending} onClick={() => onOpenChange(false)}>{t('common.cancel')}</Button>
          <Button
            variant="primary"
            icon={<Upload />}
            disabled={!file || !info}
            loading={upload.isPending}
            onClick={() => file && upload.mutate(file)}
          >
            {info && info.replaces !== null ? t('themeAdmin.replace') : t('themeAdmin.install')}
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        <input
          ref={inputRef}
          type="file"
          accept=".zip,application/zip"
          className="hidden"
          onChange={(e) => pickFile(e.target.files?.[0])}
        />
        <div
          role="button"
          tabIndex={0}
          onClick={() => inputRef.current?.click()}
          onKeyDown={(e) => (e.key === 'Enter' || e.key === ' ') && inputRef.current?.click()}
          onDragOver={(e) => { e.preventDefault(); setDragging(true); }}
          onDragLeave={() => setDragging(false)}
          onDrop={onDrop}
          className={cn(
            'flex cursor-pointer flex-col items-center justify-center gap-2 rounded-xl border border-dashed px-4 py-8 text-center transition-colors outline-none focus-visible:ring-3 focus-visible:ring-ring',
            dragging ? 'border-focus bg-surface-2' : 'border-line-strong bg-surface-2/50 hover:bg-surface-2',
          )}
        >
          <span className="flex size-10 items-center justify-center rounded-lg border border-line bg-surface text-fg-2">
            <FileArchive className="size-5" />
          </span>
          {file ? (
            <div className="space-y-0.5">
              <p className="text-sm font-medium text-fg">{file.name}</p>
              <p className="text-xs text-fg-3">{formatBytes(file.size)}</p>
            </div>
          ) : (
            <div className="space-y-0.5">
              <p className="text-sm font-medium text-fg">{t('themeAdmin.dropHint')}</p>
              <p className="text-xs text-fg-3">{t('themeAdmin.zipLimitHint')}</p>
            </div>
          )}
        </div>

        {inspect.isPending && <p role="status" className="text-sm text-fg-3">{t('themeAdmin.checking')}</p>}
        {inspect.error && <Alert tone="danger">{errorText(inspect.error)}</Alert>}
        {info && (
          <div className="space-y-2 rounded-lg border border-line p-3 text-xs text-fg-2">
            <p className="break-words font-medium">{resolveThemeText(info.name, locale) || info.short} · {info.version || '—'}</p>
            <p>{info.short} · {t('themeAdmin.packageSize', { n: info.files, size: formatBytes(info.bytes) })}</p>
            <p>{info.areas.map((a) => t(`themeAdmin.area.${a}`)).join(' / ')}</p>
            {info.replaces !== null && (
              <Alert tone="warning" title={t('themeAdmin.overwrite', { version: info.replaces || '—' })}>
                {info.assignedAreas.length > 0 && t('themeAdmin.affected', { areas: info.assignedAreas.map((a) => t(`themeAdmin.area.${a}`)).join(' / ') })}
              </Alert>
            )}
          </div>
        )}
        <Alert tone="warning">{t('themeAdmin.trust')}</Alert>
        <div className="rounded-lg border border-line bg-surface-2 px-3.5 py-2.5 text-xs leading-relaxed text-fg-3">
          {t('themeAdmin.manifestHint')}
        </div>
      </div>
    </Modal>
  );
}

function ActivateThemeModal({
  item,
  assignments,
  open,
  onOpenChange,
}: {
  item: ThemeItemDTO | null;
  assignments: Record<ThemeArea, string>;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t, locale } = useI18n();
  const qc = useQueryClient();
  const [mode, setMode] = useState<'manifest' | 'custom'>('manifest');
  const [areas, setAreas] = useState<ThemeArea[]>(['public', 'auth', 'console']);

  useEffect(() => {
    if (!item || !open) return;
    setMode(item.assignedAreas.length ? 'custom' : 'manifest');
    setAreas(item.assignedAreas.length ? item.assignedAreas : item.areas);
  }, [item, open]);

  const effectiveAreas = mode === 'custom' ? areas : (item?.areas ?? []);
  const patch: Partial<Record<ThemeArea, string>> = {};
  if (item) {
    for (const area of THEME_AREAS) {
      if (effectiveAreas.includes(area)) {
        if (assignments[area] !== item.short) patch[area] = item.short;
      } else if (assignments[area] === item.short) {
        patch[area] = DEFAULT_THEME_SHORT;
      }
    }
  }

  const activate = useMutation({
    mutationFn: () => {
      if (!item) throw new Error('missing theme');
      return api.put('/admin/themes/areas', { areaThemes: patch });
    },
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      void qc.invalidateQueries({ queryKey: ['public-config'] });
      toast.success(t('themeAdmin.activated'));
      onOpenChange(false);
    },
    onError: (err) => toast.fromError(err),
  });

  const displayName = item ? (resolveThemeText(item.name, locale) || item.short) : '';

  return (
    <Modal
      open={open}
      onOpenChange={onOpenChange}
      title={item?.active ? t('themeAdmin.scopeTitle', { name: displayName }) : t('themeAdmin.activateTitle', { name: displayName })}
      description={t('themeAdmin.scopeDesc')}
      footer={
        <>
          <Button onClick={() => onOpenChange(false)}>{t('common.cancel')}</Button>
          <Button
            variant="primary"
            disabled={!Object.keys(patch).length || (!item?.active && !effectiveAreas.length)}
            loading={activate.isPending}
            onClick={() => activate.mutate()}
          >
            {item?.active ? t('common.save') : t('themeAdmin.activateBtn')}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <FormField label={t('themeAdmin.scopeModeLabel')}>
          <Select<'manifest' | 'custom'>
            value={mode}
            onChange={setMode}
            options={[
              {
                value: 'manifest',
                label: t('themeAdmin.scopeMode.manifest'),
                description: t('themeAdmin.scopeModeDesc.manifest', {
                  areas: (item?.areas ?? []).map((a) => t(`themeAdmin.area.${a}`)).join(' / '),
                }),
              },
              {
                value: 'custom',
                label: t('themeAdmin.scopeMode.custom'),
                description: t('themeAdmin.scopeModeDesc.custom'),
              },
            ]}
          />
        </FormField>

        {mode === 'custom' && (
          <FormField label={t('themeAdmin.customAreasLabel')} description={item?.active ? t('themeAdmin.unassignHint') : t('themeAdmin.customAreasHint')}>
            <MultiSelect<ThemeArea>
              value={areas}
              onChange={setAreas}
              options={THEME_AREAS.map((a) => ({
                value: a,
                label: t(`themeAdmin.area.${a}`),
                description: t(`themeAdmin.areaDesc.${a}`),
              }))}
            />
          </FormField>
        )}

        <AssignmentChanges before={assignments} patch={patch} />
        {effectiveAreas.includes('admin') && (
          <Alert tone="warning" title={t('themeAdmin.adminAreaNoticeTitle')}>
            {t('themeAdmin.adminAreaNoticeDesc')}
          </Alert>
        )}
      </div>
    </Modal>
  );
}

function AssignmentChanges({ before, patch }: { before: Record<ThemeArea, string>; patch: Partial<Record<ThemeArea, string>> }) {
  const { t } = useI18n();
  return THEME_AREAS.map((area) => patch[area] && patch[area] !== before[area] ? (
    <div key={area} className="flex flex-wrap items-center gap-2 text-xs text-fg-3">
      {t(`themeAdmin.area.${area}`)} <Tag>{before[area]}</Tag> → <Tag tone="primary">{patch[area]}</Tag>
    </div>
  ) : null);
}

function AreaAssignmentCard({ data, onDirty }: { data: AdminThemesDTO; onDirty: (dirty: boolean) => void }) {
  const { t, locale } = useI18n();
  const qc = useQueryClient();
  const [draft, setDraft] = useState<Record<ThemeArea, string>>(data.areaThemes);

  useEffect(() => {
    setDraft(data.areaThemes);
  }, [data.areaThemes]);

  const patch = Object.fromEntries(THEME_AREAS.filter((a) => draft[a] !== data.areaThemes[a]).map((a) => [a, draft[a]]));
  const dirty = Object.keys(patch).length > 0;
  useEffect(() => onDirty(dirty), [dirty, onDirty]);

  const save = useMutation({
    mutationFn: () => api.put('/admin/themes/areas', { areaThemes: patch }),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      void qc.invalidateQueries({ queryKey: ['public-config'] });
      toast.success(t('themeAdmin.areaAssignSaved'));
    },
    onError: (err) => toast.fromError(err),
  });

  const themeOptions = data.items.map((it) => ({
    value: it.short,
    label: resolveThemeText(it.name, locale) || it.short,
    description: it.builtin ? t('themeAdmin.builtinBadge') : it.short,
  }));

  return (
    <Card>
      <CardHeader
        title={t('themeAdmin.areaAssignTitle')}
        description={t('themeAdmin.areaAssignDesc')}
        actions={
          <>
            {dirty && <Button size="sm" onClick={() => setDraft(data.areaThemes)}>{t('common.cancel')}</Button>}
            <Button size="sm" variant="primary" disabled={!dirty} loading={save.isPending} onClick={() => save.mutate()}>
              {t('common.save')}
            </Button>
          </>
        }
      />
      <CardBody className="space-y-3">
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4">
          {THEME_AREAS.map((area) => (
            <FormField key={area} label={t(`themeAdmin.area.${area}`)} description={t(`themeAdmin.areaDesc.${area}`)}>
              <Select<string>
                value={draft[area]}
                onChange={(val) => setDraft((prev) => ({ ...prev, [area]: val }))}
                options={themeOptions}
                aria-label={t(`themeAdmin.area.${area}`)}
              />
            </FormField>
          ))}
        </div>
        <AssignmentChanges before={data.areaThemes} patch={patch} />
        {draft.admin !== DEFAULT_THEME_SHORT && dirty && (
          <Alert tone="warning" title={t('themeAdmin.adminAreaNoticeTitle')}>
            {t('themeAdmin.adminAreaNoticeDesc')}
          </Alert>
        )}
      </CardBody>
    </Card>
  );
}

function CustomHtmlCard({ data, onDirty }: { data: AdminThemesDTO; onDirty: (dirty: boolean) => void }) {
  const { t } = useI18n();
  const qc = useQueryClient();
  const [customTitle, setCustomTitle] = useState(data.customTitle);
  const [customDescription, setCustomDescription] = useState(data.customDescription);
  const [customCss, setCustomCss] = useState(data.customCss);
  const [customHead, setCustomHead] = useState(data.customHead);
  const [customBody, setCustomBody] = useState(data.customBody);

  const dirty = customTitle !== data.customTitle || customDescription !== data.customDescription
    || customCss !== data.customCss || customHead !== data.customHead || customBody !== data.customBody;
  useEffect(() => onDirty(dirty), [dirty, onDirty]);
  const invalid = [customCss, customHead, customBody].some((code) => new Blob([code]).size > THEME_CUSTOM_HTML_LIMIT);
  const reset = () => {
    setCustomTitle(data.customTitle);
    setCustomDescription(data.customDescription);
    setCustomCss(data.customCss);
    setCustomHead(data.customHead);
    setCustomBody(data.customBody);
  };
  useEffect(reset, [data.customTitle, data.customDescription, data.customCss, data.customHead, data.customBody]);

  const save = useMutation({
    mutationFn: () =>
      api.put('/admin/themes/custom', {
        customTitle,
        customDescription,
        customCss,
        customHead,
        customBody,
      }),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin-themes'] });
      void qc.invalidateQueries({ queryKey: ['public-config'] });
      toast.success(t('adminSettings.saved'));
    },
    onError: (err) => toast.fromError(err),
  });

  return (
    <Card>
      <CardHeader
        title={t('themeAdmin.customCardTitle')}
        description={t('themeAdmin.customCardDesc')}
        actions={
          <Tag className="font-mono">
            <Code2 className="mr-1 size-3" />
            index.html
          </Tag>
        }
      />
      <CardBody>
        <FormRow label={t('themeAdmin.customTitle')} hint={t('themeAdmin.customTitleHint')}>
          <Input
            className="max-w-md"
            maxLength={120}
            value={customTitle}
            onChange={(e) => setCustomTitle(e.target.value)}
            placeholder="PaleDove"
          />
        </FormRow>

        <FormRow label={t('themeAdmin.customDescription')} hint={t('themeAdmin.customDescriptionHint')}>
          <Input
            className="max-w-xl"
            maxLength={500}
            value={customDescription}
            onChange={(e) => setCustomDescription(e.target.value)}
            placeholder="PaleDove Cloud Panel"
          />
        </FormRow>

        <FormRow label={t('themeAdmin.customCss')} hint={t('themeAdmin.customCssHint')}>
          <Textarea
            rows={6}
            className="max-w-2xl font-mono text-xs"
            value={customCss}
            onChange={(e) => setCustomCss(e.target.value)}
            placeholder={':root[data-pd-area="public"] .pd-home-hero {\n  /* 主页自定义样式 */\n}\n:root[data-pd-area="console"] .pd-sidebar {\n  /* 用户控制台自定义样式 */\n}'}
          />
        </FormRow>

        <FormRow label={t('themeAdmin.customHead')} hint={t('themeAdmin.customHeadHint')}>
          <Textarea
            rows={5}
            className="max-w-2xl font-mono text-xs"
            value={customHead}
            onChange={(e) => setCustomHead(e.target.value)}
            placeholder={'<link rel="stylesheet" href="https://fonts.googleapis.com/..." />'}
          />
        </FormRow>

        <FormRow label={t('themeAdmin.customBody')} hint={t('themeAdmin.customBodyHint')}>
          <Textarea
            rows={5}
            className="max-w-2xl font-mono text-xs"
            value={customBody}
            onChange={(e) => setCustomBody(e.target.value)}
            placeholder={'<script>\n  // Custom analytics or widget\n</script>'}
          />
        </FormRow>

        {invalid && <Alert tone="danger">{t('themeAdmin.codeLimit')}</Alert>}
        <div className="mt-4 flex flex-wrap items-center justify-end gap-2 border-t border-line pt-4">
          <Button className="mr-auto" variant="ghost" icon={<RotateCcw />} onClick={() => {
            setCustomTitle(''); setCustomDescription(''); setCustomCss(''); setCustomHead(''); setCustomBody('');
          }}>{t('themeAdmin.clear')}</Button>
          <Button disabled={!dirty} onClick={reset}>{t('common.cancel')}</Button>
          <Button disabled={!dirty || invalid} variant="primary" loading={save.isPending} onClick={() => save.mutate()}>
            {t('common.save')}
          </Button>
        </div>
      </CardBody>
    </Card>
  );
}
