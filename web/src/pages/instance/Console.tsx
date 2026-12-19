import RFB from '@novnc/novnc';
import { Info, Maximize2, Minimize2, Monitor, Play, RefreshCw, SquareTerminal, Unplug } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { isVmType } from '@/shared';
import { Button } from '@/components/ui/button';
import { Card } from '@/components/ui/misc';
import { useInstanceApiPath, useMarketLocked, type AnyInstance } from '@/hooks/instances';
import { useI18n } from '@/i18n';
import { api } from '@/lib/api';
import { cn } from '@/lib/cn';
import { TerminalSettings, WebTerminal, type TerminalHandle, type TerminalStatus } from './Terminal';

type ConsoleMode = 'console' | 'vga';
type ConsoleStatus = 'idle' | TerminalStatus;

const STATUS_DOT: Record<ConsoleStatus, string> = {
  idle: 'bg-fg-4',
  connecting: 'animate-pulse bg-warning',
  connected: 'bg-success',
  closed: 'bg-fg-4',
};

export default function Console({ inst }: { inst: AnyInstance }) {
  const { t } = useI18n();
  const path = useInstanceApiPath(inst.id);
  const locked = useMarketLocked(inst);
  const vm = isVmType(inst.type);
  const running = inst.status === 'RUNNING';
  const enabled = running && !locked;

  const [mode, setMode] = useState<ConsoleMode>(vm ? 'vga' : 'console');
  const [active, setActive] = useState(false);
  const [nonce, setNonce] = useState(0);
  const [status, setStatus] = useState<TerminalStatus>('connecting');
  const [full, setFull] = useState(false);

  const display = useRef<HTMLDivElement>(null);
  const rfb = useRef<RFB | null>(null);
  const termHandle = useRef<TerminalHandle>(null);

  const effectiveMode: ConsoleMode = vm ? mode : 'console';
  const effectiveStatus: ConsoleStatus = !active ? 'idle' : status;

  // 实例停止运行或进入锁定状态时，自动结束当前会话并退出全屏
  useEffect(() => {
    if (!enabled) {
      setActive(false);
      setFull(false);
    }
  }, [enabled]);

  // 仅在用户主动点击连接后才向 PVE 申请一次性 VNC 票据并建立 noVNC 会话
  useEffect(() => {
    if (!active || !enabled || effectiveMode !== 'vga' || !display.current) return;
    let disposed = false;
    let client: RFB | null = null;
    setStatus('connecting');
    const container = display.current;
    void (async () => {
      try {
        const ticket = await api.post<{ token: string; password: string }>(`${path}/console/vnc`);
        if (disposed || !container) return;
        const proto = location.protocol === 'https:' ? 'wss' : 'ws';
        const url = `${proto}://${location.host}/api${path}/console?type=vga&token=${encodeURIComponent(ticket.token)}`;
        client = new RFB(container, url, { credentials: { password: ticket.password } });
        client.scaleViewport = true;
        client.resizeSession = false;
        client.addEventListener('connect', () => {
          if (!disposed) setStatus('connected');
        });
        client.addEventListener('disconnect', () => {
          if (!disposed) setStatus('closed');
        });
        rfb.current = client;
      } catch {
        if (!disposed) setStatus('closed');
      }
    })();
    return () => {
      disposed = true;
      client?.disconnect();
      rfb.current = null;
    };
  }, [active, enabled, effectiveMode, nonce, path]);

  const connect = () => {
    if (!enabled) return;
    setStatus('connecting');
    setActive(true);
    setNonce((v) => v + 1);
  };

  const reconnect = () => {
    if (!enabled) return;
    setStatus('connecting');
    setActive(true);
    setNonce((v) => v + 1);
  };

  const disconnect = () => {
    setActive(false);
    setFull(false);
  };

  const selectMode = (next: ConsoleMode) => {
    if (next === effectiveMode) return;
    setMode(next);
    // 切换模式时断开旧会话，回到待连接状态，由用户决定何时连接
    setActive(false);
    setFull(false);
  };

  const statusText = !enabled
    ? (locked ? t('console.status.idle') : t('terminal.needRunning'))
    : effectiveStatus === 'idle'
      ? t('console.status.idle')
      : t(`terminal.status.${effectiveStatus}`);

  const modeLabel = effectiveMode === 'vga' ? t('console.vnc') : t('console.serial');
  const modeDesc = effectiveMode === 'vga' ? t('console.vncDesc') : t('console.serialDesc');

  return (
    <Card className={cn('overflow-hidden', full && 'fixed inset-0 z-50 flex flex-col rounded-none border-0 shadow-none')}>
      {/* 顶部控制栏：模式切换、连接状态与显式连接/断开操作 */}
      <div className="flex flex-wrap items-center justify-between gap-2.5 border-b border-line bg-surface px-3.5 py-2.5 sm:px-4">
        <div className="flex flex-wrap items-center gap-2.5">
          {vm ? (
            <div role="tablist" aria-label={t('console.title')} className="inline-flex items-center rounded-md bg-surface-3 p-0.5">
              {(
                [
                  { value: 'vga', label: t('console.vnc'), icon: <Monitor className="size-3.5 shrink-0" /> },
                  { value: 'console', label: t('console.serial'), icon: <SquareTerminal className="size-3.5 shrink-0" /> },
                ] as const
              ).map((item) => {
                const selected = effectiveMode === item.value;
                return (
                  <button
                    key={item.value}
                    type="button"
                    role="tab"
                    data-no-press
                    aria-selected={selected}
                    onClick={() => selectMode(item.value)}
                    className={cn(
                      'inline-flex h-7 items-center gap-1.5 rounded px-2.5 text-xs font-medium whitespace-nowrap transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring',
                      selected ? 'bg-surface text-fg shadow-xs ring-1 ring-line-strong' : 'text-fg-2 hover:text-fg',
                    )}
                  >
                    {item.icon}
                    {item.label}
                  </button>
                );
              })}
            </div>
          ) : (
            <span className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line bg-surface-2 px-2.5 text-xs font-medium text-fg">
              <SquareTerminal className="size-3.5 text-fg-3" />
              {t('console.serial')}
            </span>
          )}

          <span className="inline-flex items-center gap-1.5 text-xs text-fg-3">
            <span className={cn('size-2 shrink-0 rounded-full', enabled ? STATUS_DOT[effectiveStatus] : 'bg-fg-4')} aria-hidden />
            {statusText}
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {!active ? (
            <Button size="sm" variant="primary" icon={<Play />} disabled={!enabled} onClick={connect}>
              {t('console.connect')}
            </Button>
          ) : (
            <>
              {effectiveMode === 'console' && (
                <TerminalSettings
                  handle={() => termHandle.current}
                  name={inst.hostname}
                  className="flex size-7 items-center justify-center rounded-md border border-line bg-surface p-0 text-fg-2 shadow-xs hover:border-line-strong hover:bg-surface-2 hover:text-fg data-popup-open:bg-surface-2 data-popup-open:text-fg [&_svg]:size-3.5"
                />
              )}
              {effectiveMode === 'vga' && (
                <Button
                  size="sm"
                  disabled={effectiveStatus !== 'connected'}
                  title={t('console.sendCtrlAltDel')}
                  onClick={() => rfb.current?.sendCtrlAltDel()}
                >
                  Ctrl+Alt+Del
                </Button>
              )}
              <Button size="sm" icon={<RefreshCw />} disabled={!enabled} onClick={reconnect}>
                {t('terminal.reconnect')}
              </Button>
              <Button
                size="icon-sm"
                icon={full ? <Minimize2 /> : <Maximize2 />}
                aria-label={full ? t('terminal.exitFullscreen') : t('terminal.fullscreen')}
                title={full ? t('terminal.exitFullscreen') : t('terminal.fullscreen')}
                className="hidden sm:inline-flex"
                onClick={() => setFull((v) => !v)}
              />
              <Button size="sm" variant="danger-ghost" icon={<Unplug />} onClick={disconnect}>
                {t('console.disconnect')}
              </Button>
            </>
          )}
        </div>
      </div>

      {/* 主体视口：未连接时展示就绪引导，不主动发起 WebSocket 连接 */}
      <div className={cn('relative bg-surface-2/60', full ? 'min-h-0 flex-1' : 'h-[60dvh] min-h-80')}>
        {!active ? (
          <div className="flex h-full flex-col items-center justify-center px-6 py-10 text-center">
            <div className="mb-3.5 flex size-12 items-center justify-center rounded-xl border border-line bg-surface text-fg-2 shadow-xs">
              {effectiveMode === 'vga' ? <Monitor className="size-5" /> : <SquareTerminal className="size-5" />}
            </div>
            <h3 className="text-sm font-semibold text-fg">{modeLabel}</h3>
            <p className="mt-1 max-w-md text-xs leading-relaxed text-fg-2">{modeDesc}</p>
            <p className="mt-2 max-w-md text-xs leading-relaxed text-fg-3">
              {locked ? t('console.lockedHint') : !running ? t('console.needRunning') : t('console.readyDesc')}
            </p>
            {enabled && (
              <div className="mt-5">
                <Button variant="primary" icon={<Play />} onClick={connect}>
                  {t('console.connect')}
                </Button>
              </div>
            )}
          </div>
        ) : effectiveMode === 'vga' ? (
          <>
            <div ref={display} className="h-full w-full bg-[#0a0a0a]" />
            {effectiveStatus === 'closed' && (
              <div className="absolute inset-0 flex flex-col items-center justify-center bg-black/70 px-6 text-center text-neutral-200 backdrop-blur-[2px]">
                <Monitor className="mb-3 size-8 text-neutral-400" />
                <div className="text-sm font-medium">{t('console.disconnectedTitle')}</div>
                <p className="mt-1 max-w-sm text-xs text-neutral-400">{t('console.disconnectedDesc')}</p>
                <div className="mt-4 flex items-center gap-2">
                  <Button size="sm" variant="primary" icon={<RefreshCw />} disabled={!enabled} onClick={reconnect}>
                    {t('terminal.reconnect')}
                  </Button>
                  <Button size="sm" onClick={disconnect}>
                    {t('console.backToIdle')}
                  </Button>
                </div>
              </div>
            )}
          </>
        ) : (
          <WebTerminal key={nonce} handle={termHandle} url={`${path}/console`} onStatus={setStatus} onReconnect={reconnect} />
        )}
      </div>

      {/* 底部使用提示（全屏时隐藏以留出完整操作区域） */}
      {!full && (
        <div className="flex items-start gap-2 border-t border-line bg-surface-2/40 px-4 py-2.5 text-xs leading-relaxed text-fg-3">
          <Info className="mt-0.5 size-3.5 shrink-0 text-fg-4" aria-hidden />
          <span>{t('console.hint')}</span>
        </div>
      )}
    </Card>
  );
}
