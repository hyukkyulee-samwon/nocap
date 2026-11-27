import { useCallback, useEffect, useState } from 'react';
import {
  ArrowUpCircle,
  Bell,
  CheckCircle2,
  ExternalLink,
  Keyboard,
  Power,
  RefreshCw,
  ShieldCheck,
  Terminal,
  UserPlus,
  X,
} from 'lucide-react';
import { api } from '../api';
import type { Lang } from '../i18n';
import type { SetupStatus, UpdateStatus } from '../types';
import { LogoMark } from './Logo';

interface Props {
  open: boolean;
  lang: Lang;
  updateStatus: UpdateStatus | null;
  onUpdateStatusChange: (u: UpdateStatus) => void;
  onClose: () => void;
  onDiscover: () => Promise<void>;
  onOpenAddAccount: () => void;
  onStatusUpdated: (s: SetupStatus) => void;
  onToast: (msg: string) => void;
}

export function SetupGuideModal({
  open,
  lang,
  updateStatus,
  onUpdateStatusChange,
  onClose,
  onDiscover,
  onOpenAddAccount,
  onStatusUpdated,
  onToast,
}: Props) {
  const ko = lang === 'ko';
  const [status, setStatus] = useState<SetupStatus | null>(null);
  const [checking, setChecking] = useState(false);
  const [installingCli, setInstallingCli] = useState(false);
  const [discovering, setDiscovering] = useState(false);
  const [togglingAutostart, setTogglingAutostart] = useState(false);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [applyingUpdate, setApplyingUpdate] = useState(false);

  const checkStatus = useCallback(async () => {
    setChecking(true);
    try {
      const s = await api.getSetupStatus();
      setStatus(s);
      onStatusUpdated(s);
    } catch {
      // ignore
    } finally {
      setChecking(false);
    }
  }, [onStatusUpdated]);

  useEffect(() => {
    if (!open) return;
    checkStatus();
    if (!updateStatus) {
      api
        .checkUpdates(false)
        .then(onUpdateStatusChange)
        .catch(() => {});
    }
    // Auto-recheck when user comes back from macOS System Settings
    const onFocus = () => checkStatus();
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [open, checkStatus, updateStatus, onUpdateStatusChange]);

  useEffect(() => {
    if (!open || !updateStatus?.updating) return;
    const id = setInterval(() => {
      api
        .getUpdateStatus()
        .then((u) => {
          onUpdateStatusChange(u);
          if (!u.updating) {
            setApplyingUpdate(false);
          }
        })
        .catch(() => {});
    }, 1200);
    return () => clearInterval(id);
  }, [open, updateStatus?.updating, onUpdateStatusChange]);

  if (!open) return null;

  const handleOpenSettings = async (pane: 'accessibility' | 'notifications') => {
    try {
      await api.openMacSettings(pane);
    } catch {
      onToast(ko ? '시스템 설정을 열지 못했습니다.' : 'Failed to open System Settings');
    }
  };

  const handleInstallCli = async () => {
    setInstallingCli(true);
    try {
      const res = await api.installCliAndSkills();
      setStatus(res.status);
      onStatusUpdated(res.status);
      onToast(
        ko
          ? `nocap CLI 및 채팅 Skill 설치 완료 (${res.skills_installed.join(', ') || 'CLI'})`
          : `Installed nocap CLI & Skills (${res.skills_installed.join(', ') || 'CLI'})`,
      );
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Install failed');
    } finally {
      setInstallingCli(false);
    }
  };

  const handleDiscoverClick = async () => {
    setDiscovering(true);
    try {
      await onDiscover();
      await checkStatus();
    } finally {
      setDiscovering(false);
    }
  };

  const handleTestAlert = async () => {
    try {
      await api.testNotification();
      onToast(ko ? '테스트 알림을 보냈습니다.' : 'Sent a macOS test notification.');
    } catch {
      onToast(ko ? '알림 전송 실패' : 'Notification failed');
    }
  };

  const handleToggleAutostart = async () => {
    if (!status) return;
    setTogglingAutostart(true);
    try {
      const next = !status.launch_at_login;
      const res = await api.setLaunchAtLogin(next);
      setStatus(res.status);
      onStatusUpdated(res.status);
      onToast(
        res.launch_at_login
          ? ko
            ? 'macOS 로그인 시 자동 실행이 켜졌습니다.'
            : 'Launch at Login enabled.'
          : ko
            ? 'macOS 로그인 시 자동 실행이 꺼졌습니다.'
            : 'Launch at Login disabled.',
      );
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Failed to update Launch at Login');
    } finally {
      setTogglingAutostart(false);
    }
  };

  const handleCheckUpdate = async () => {
    setCheckingUpdate(true);
    try {
      const u = await api.checkUpdates(true);
      onUpdateStatusChange(u);
      onToast(
        u.update_available
          ? ko
            ? `새 버전(${u.latest_version ? `v${u.latest_version}` : u.latest_commit})이 있습니다!`
            : `Update available (${u.latest_version ? `v${u.latest_version}` : u.latest_commit})!`
          : ko
            ? `최신 버전(v${u.current_version})을 사용 중입니다.`
            : `You are on the latest version (v${u.current_version}).`,
      );
    } catch {
      onToast(ko ? '업데이트 확인 실패' : 'Update check failed');
    } finally {
      setCheckingUpdate(false);
    }
  };

  const handleApplyUpdate = async () => {
    setApplyingUpdate(true);
    try {
      const u = await api.applyUpdate();
      onUpdateStatusChange(u);
      onToast(
        ko
          ? '업데이트를 설치 중입니다. 완료되면 앱이 자동으로 재시작됩니다.'
          : 'Installing update — nocap will restart automatically when ready.',
      );
    } catch (e) {
      setApplyingUpdate(false);
      onToast(e instanceof Error ? e.message : 'Update failed');
    }
  };

  const handleToggleAutoInstall = async () => {
    if (!updateStatus) return;
    try {
      const next = !updateStatus.prefs.auto_install_releases;
      const u = await api.setUpdatePrefs({ auto_install_releases: next });
      onUpdateStatusChange(u);
      onToast(
        next
          ? ko
            ? '새 릴리즈 자동 업데이트가 켜졌습니다.'
            : 'Automatic release updates enabled.'
          : ko
            ? '자동 업데이트가 꺼졌습니다 (알림만 표시).'
            : 'Automatic updates paused (notify only).',
      );
    } catch {
      onToast(ko ? '설정 저장 실패' : 'Failed to save preference');
    }
  };

  const allReady = status && status.ready_count === status.total_steps;

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-xs">
      <div
        className="max-h-[90vh] w-full max-w-xl overflow-y-auto rounded-2xl border shadow-2xl"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
      >
        {/* Header */}
        <div
          className="flex items-start justify-between gap-3 px-6 py-5"
          style={{ borderBottom: '1px solid var(--border)' }}
        >
          <div className="flex items-center gap-3">
            <LogoMark size={34} className="shrink-0" />
            <div>
              <div className="flex items-center gap-2">
                <h2 className="text-base font-bold tracking-tight">
                  {ko ? 'macOS 초기 설정 & 권한 안내' : 'macOS Setup & Permissions'}
                </h2>
                {status && (
                  <span
                    className="rounded-full px-2 py-0.5 font-mono-num text-[10px] font-semibold"
                    style={
                      allReady
                        ? { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
                        : { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
                    }
                  >
                    {allReady
                      ? ko
                        ? '모두 준비됨'
                        : 'All Ready'
                      : `${status.ready_count}/${status.total_steps}`}
                  </span>
                )}
              </div>
              <p className="mt-0.5 text-xs" style={{ color: 'var(--ink-secondary)' }}>
                {ko
                  ? '자동 붙여넣기·로컬 계정 감지·채팅 내 CLI까지 1분 안에 끝내는 체크리스트입니다.'
                  : 'Quick 1-minute checklist to unlock auto-paste, local discovery, and in-chat CLI.'}
              </p>
            </div>
          </div>

          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 transition hover:opacity-70 cursor-pointer"
            style={{ color: 'var(--ink-muted)' }}
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Checklist Body */}
        <div className="space-y-3 p-6">
          {/* Step 1: Accessibility Permission (Auto-Paste into Native Apps) */}
          <div
            className="rounded-xl border p-4"
            style={{
              borderColor: status?.accessibility_granted ? 'var(--border)' : 'var(--warn-border)',
              backgroundColor: status?.accessibility_granted
                ? 'var(--surface-subtle)'
                : 'var(--warn-bg)',
            }}
          >
            <div className="flex items-start justify-between gap-3">
              <div className="flex items-start gap-3">
                <div
                  className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                  style={{ backgroundColor: 'var(--surface)', border: '1px solid var(--border)' }}
                >
                  <Keyboard className="h-4 w-4" />
                </div>
                <div>
                  <div className="flex items-center gap-2">
                    <span className="text-xs font-bold">
                      {ko
                        ? '1. 세션 전송 방식 & 손쉬운 사용 권한 (선택)'
                        : '1. Thread Handoff & Accessibility (Optional)'}
                    </span>
                    <StatusPill
                      ok={Boolean(status?.accessibility_granted)}
                      okLabel={ko ? '허용됨' : 'Granted'}
                      todoLabel={ko ? '선택 사항' : 'Optional'}
                    />
                  </div>
                  <p className="mt-1 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? 'Codex·Claude는 네이티브 CLI와 공식 딥링크로 권한 없이도 정확한 스레드에 바로 이동·전송됩니다. Antigravity는 외부 대화 딥링크 미지원으로 다른 대화 오염을 막기 위해 안전 복사(클립보드 복사 후 직접 ⌘V)로 동작합니다.'
                      : 'Codex & Claude resume and jump to exact threads directly via native CLI & official deep links (no Accessibility needed). Antigravity uses Safe Copy mode (clipboard + app focus) so it never pastes into the wrong chat.'}
                  </p>
                  {!status?.accessibility_granted && (
                    <ol
                      className="mt-2 list-decimal space-y-0.5 pl-4 text-[11px]"
                      style={{ color: 'var(--ink-secondary)' }}
                    >
                      <li>
                        {ko
                          ? '아래 [손쉬운 사용 열기] 클릭 → 시스템 설정이 바로 열립니다.'
                          : 'Click Open Accessibility below to jump directly to System Settings.'}
                      </li>
                      <li>
                        {ko
                          ? '목록에서 nocap (또는 + 버튼으로 nocap.app 추가) 스위치를 ON으로 켜세요.'
                          : 'Toggle nocap ON (or click + and add nocap.app if it is not listed yet).'}
                      </li>
                      <li>
                        {ko
                          ? '이미 nocap이 켜져 있는데 계속 미승인으로 뜨면(앱 업데이트 후), 목록에서 한 번 껐다가 다시 켜거나 -로 제거 후 /Applications/nocap.app을 다시 추가해 주세요.'
                          : 'If nocap is already toggled ON after an app update, toggle it OFF then ON once (or remove & re-add /Applications/nocap.app) to refresh macOS signature trust.'}
                      </li>
                      <li>
                        {ko
                          ? '이 창으로 돌아오면 자동으로 상태가 갱신됩니다.'
                          : 'Return to this window — status updates automatically.'}
                      </li>
                    </ol>
                  )}
                </div>
              </div>
            </div>
            <div className="mt-3 flex flex-wrap items-center gap-2 pl-11">
              <button
                type="button"
                onClick={() => handleOpenSettings('accessibility')}
                className="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer"
                style={{
                  backgroundColor: 'var(--btn-primary-bg)',
                  color: 'var(--btn-primary-ink)',
                }}
              >
                <ExternalLink className="h-3.5 w-3.5" />
                {ko ? '손쉬운 사용 열기' : 'Open Accessibility'}
              </button>
              <button
                type="button"
                onClick={checkStatus}
                className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                style={{
                  backgroundColor: 'var(--surface)',
                  borderColor: 'var(--border-strong)',
                  color: 'var(--ink-secondary)',
                }}
              >
                <RefreshCw className={`h-3 w-3 ${checking ? 'animate-spin' : ''}`} />
                {ko ? '다시 확인' : 'Re-check'}
              </button>
            </div>
          </div>

          {/* Step 2: Connected Accounts + Keychain Guidance */}
          <div
            className="rounded-xl border p-4"
            style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
          >
            <div className="flex items-start gap-3">
              <div
                className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                style={{ backgroundColor: 'var(--surface)', border: '1px solid var(--border)' }}
              >
                <UserPlus className="h-4 w-4" />
              </div>
              <div className="flex-1">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-bold">
                    {ko ? '2. AI 계정 연결 & 키체인 허용' : '2. Connect AI Accounts & Keychain'}
                  </span>
                  <StatusPill
                    ok={(status?.accounts_count ?? 0) > 0}
                    okLabel={ko ? `${status?.accounts_count ?? 0}개 연결됨` : `${status?.accounts_count ?? 0} connected`}
                    todoLabel={ko ? '계정 없음' : 'Not connected'}
                  />
                </div>
                <p className="mt-1 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                  {ko
                    ? '로컬 감지 시 macOS 키체인 팝업이 뜨면 "항상 허용"을 한 번만 눌러주세요. 추가 멀티 계정은 Firefox/Chrome OAuth로 연결합니다.'
                    : 'Click "Always Allow" once if macOS asks for Keychain access during local scan. Add extra accounts via isolated browser OAuth.'}
                </p>
                <div className="mt-3 flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    disabled={discovering}
                    onClick={handleDiscoverClick}
                    className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                  >
                    {discovering
                      ? ko
                        ? '감지 중...'
                        : 'Scanning...'
                      : ko
                        ? '로컬 계정 자동 감지'
                        : 'Discover Local Logins'}
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      onClose();
                      onOpenAddAccount();
                    }}
                    className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    {ko ? 'OAuth 멀티계정 추가' : 'Add OAuth Account'}
                  </button>
                </div>
              </div>
            </div>
          </div>

          {/* Step 3: In-Chat CLI + Agent Skill */}
          <div
            className="rounded-xl border p-4"
            style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
          >
            <div className="flex items-start gap-3">
              <div
                className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                style={{ backgroundColor: 'var(--surface)', border: '1px solid var(--border)' }}
              >
                <Terminal className="h-4 w-4" />
              </div>
              <div className="flex-1">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-bold">
                    {ko ? '3. 채팅 안 바로 실행 (nocap CLI + Skill)' : '3. In-Chat CLI & Agent Skill'}
                  </span>
                  <StatusPill
                    ok={Boolean(status?.cli_installed && (status?.skills_installed.length ?? 0) > 0)}
                    okLabel={
                      status?.skills_installed.length
                        ? status.skills_installed.join(' · ')
                        : ko
                          ? '설치됨'
                          : 'Installed'
                    }
                    todoLabel={ko ? '미설치' : 'Not installed'}
                  />
                </div>
                <p className="mt-1 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                  {ko
                    ? 'Claude Code · Codex · Antigravity 채팅창에서 "뭐부터 쓸까?"만 쳐도 즉시 잔여량과 만료 임박 리셋권을 알려줍니다.'
                    : 'Ask "what should I cook?" inside Claude Code, Codex, or Antigravity chat with zero MCP token overhead.'}
                </p>
                <div className="mt-3 flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    disabled={installingCli}
                    onClick={handleInstallCli}
                    className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                  >
                    {installingCli
                      ? ko
                        ? '설치 중...'
                        : 'Installing...'
                      : status?.cli_installed
                        ? ko
                          ? 'CLI + Skill 다시 동기화'
                          : 'Re-sync CLI & Skills'
                        : ko
                          ? '원클릭 CLI + Skill 설치'
                          : '1-Click Install CLI & Skills'}
                  </button>
                  {status?.cli_path && (
                    <span className="font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                      {status.cli_path}
                    </span>
                  )}
                </div>
              </div>
            </div>
          </div>

          {/* Step 4: macOS Notifications */}
          <div
            className="rounded-xl border p-4"
            style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
          >
            <div className="flex items-start gap-3">
              <div
                className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                style={{ backgroundColor: 'var(--surface)', border: '1px solid var(--border)' }}
              >
                <Bell className="h-4 w-4" />
              </div>
              <div className="flex-1">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-bold">
                    {ko ? '4. 만료 임박 macOS 알림' : '4. macOS Expiry & Reset Alerts'}
                  </span>
                  <StatusPill
                    ok={Boolean(status?.notifications_enabled)}
                    okLabel={ko ? '켜짐' : 'Enabled'}
                    todoLabel={ko ? '꺼짐' : 'Muted'}
                  />
                </div>
                <p className="mt-1 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                  {ko
                    ? 'Banked Reset 24시간 내 만료, 재결제 D-3, 5시간 한도 복구 시 macOS 배너로 알려드립니다.'
                    : 'Notifies you on <24h Banked Reset expiry, D-3 renewals, and 5h window recovery.'}
                </p>
                <div className="mt-3 flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    onClick={handleTestAlert}
                    className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                  >
                    {ko ? '테스트 알림 보내기' : 'Send Test Alert'}
                  </button>
                  <button
                    type="button"
                    onClick={() => handleOpenSettings('notifications')}
                    className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    <ExternalLink className="h-3 w-3" />
                    {ko ? '알림 설정 열기' : 'Notification Settings'}
                  </button>
                </div>
              </div>
            </div>
          </div>

          {/* Step 5: Launch at Login (macOS) */}
          {status?.is_macos && (
            <div
              className="flex items-center justify-between gap-3 rounded-xl border p-4"
              style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
            >
              <div className="flex items-start gap-3">
                <div
                  className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                  style={{ backgroundColor: 'var(--surface)', border: '1px solid var(--border)' }}
                >
                  <Power className="h-4 w-4" />
                </div>
                <div>
                  <div className="flex items-center gap-2">
                    <span className="text-xs font-bold">
                      {ko ? '5. macOS 로그인 시 자동 실행' : '5. Launch at Login (Menu Bar)'}
                    </span>
                    <StatusPill
                      ok={Boolean(status?.launch_at_login)}
                      okLabel={ko ? '켜짐' : 'Enabled'}
                      todoLabel={ko ? '선택' : 'Optional'}
                    />
                  </div>
                  <p className="mt-1 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                    {ko
                      ? 'Mac을 재부팅해도 nocap이 자동으로 메뉴바에서 실행됩니다.'
                      : 'Automatically starts nocap in your macOS menu bar whenever you log in.'}
                  </p>
                </div>
              </div>
              <button
                type="button"
                disabled={togglingAutostart}
                onClick={handleToggleAutostart}
                className="shrink-0 rounded-lg border px-3 py-1.5 text-xs font-semibold transition hover:opacity-85 cursor-pointer disabled:opacity-50"
                style={
                  status?.launch_at_login
                    ? {
                        backgroundColor: 'var(--btn-primary-bg)',
                        color: 'var(--btn-primary-ink)',
                        borderColor: 'transparent',
                      }
                    : {
                        backgroundColor: 'var(--surface)',
                        color: 'var(--ink)',
                        borderColor: 'var(--border-strong)',
                      }
                }
              >
                {status?.launch_at_login
                  ? ko
                    ? '자동 실행 끄기'
                    : 'Turn Off'
                  : ko
                    ? '자동 실행 켜기'
                    : 'Enable'}
              </button>
            </div>
          )}

          {/* Step 6: Automatic Updates (GitHub Releases + Source) */}
          <div
            className="rounded-xl border p-4"
            style={{
              borderColor: updateStatus?.update_available ? 'var(--ok-ink)' : 'var(--border)',
              backgroundColor: 'var(--surface-subtle)',
            }}
          >
            <div className="flex items-start gap-3">
              <div
                className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                style={{ backgroundColor: 'var(--surface)', border: '1px solid var(--border)' }}
              >
                <ArrowUpCircle className="h-4 w-4" />
              </div>
              <div className="flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-xs font-bold">
                    {ko ? '6. 자동 업데이트' : '6. Automatic Updates'}
                  </span>
                  {updateStatus && (
                    <span className="font-mono-num text-[10px]" style={{ color: 'var(--ink-muted)' }}>
                      v{updateStatus.current_version} ({updateStatus.current_commit})
                    </span>
                  )}
                  {updateStatus && (
                    <StatusPill
                      ok={!updateStatus.update_available}
                      okLabel={ko ? '최신 버전' : 'Up to date'}
                      todoLabel={
                        updateStatus.update_kind === 'release' && updateStatus.latest_version
                          ? ko
                            ? `v${updateStatus.latest_version} 업데이트 가능`
                            : `v${updateStatus.latest_version} available`
                          : ko
                            ? '새 커밋 있음'
                            : 'New commit'
                      }
                    />
                  )}
                </div>
                <p className="mt-1 text-[11.5px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                  {ko
                    ? '6시간마다 GitHub Releases를 자동 확인하며, 앱 안에서 원클릭으로 최신 버전을 받아 자동 재시작합니다.'
                    : 'Checks GitHub Releases every 6h and updates nocap.app + CLI in one click with automatic restart.'}
                </p>
                {updateStatus?.progress && (
                  <p className="mt-1.5 font-mono-num text-[11px] font-medium" style={{ color: 'var(--ok-ink)' }}>
                    {updateStatus.progress}
                  </p>
                )}
                {updateStatus?.last_error && (
                  <p className="mt-1.5 text-[11px]" style={{ color: 'var(--danger-ink)' }}>
                    {updateStatus.last_error}
                  </p>
                )}
                <div className="mt-3 flex flex-wrap items-center gap-2">
                  {updateStatus?.update_available && updateStatus.can_self_update && (
                    <button
                      type="button"
                      disabled={applyingUpdate || updateStatus.updating}
                      onClick={handleApplyUpdate}
                      className="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-50"
                      style={{
                        backgroundColor: 'var(--btn-primary-bg)',
                        color: 'var(--btn-primary-ink)',
                      }}
                    >
                      <ArrowUpCircle className="h-3.5 w-3.5" />
                      {applyingUpdate || updateStatus.updating
                        ? ko
                          ? '업데이트 중...'
                          : 'Updating...'
                        : ko
                          ? '지금 업데이트 & 재시작'
                          : 'Update & Restart'}
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={checkingUpdate || Boolean(updateStatus?.updating)}
                    onClick={handleCheckUpdate}
                    className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                  >
                    <RefreshCw className={`h-3 w-3 ${checkingUpdate ? 'animate-spin' : ''}`} />
                    {ko ? '업데이트 확인' : 'Check Now'}
                  </button>
                  {updateStatus && (
                    <button
                      type="button"
                      onClick={handleToggleAutoInstall}
                      className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                      style={{
                        backgroundColor: 'var(--surface)',
                        borderColor: 'var(--border)',
                        color: 'var(--ink-secondary)',
                      }}
                    >
                      {updateStatus.prefs.auto_install_releases
                        ? ko
                          ? '자동 설치 ON'
                          : 'Auto-install ON'
                        : ko
                          ? '자동 설치 OFF'
                          : 'Auto-install OFF'}
                    </button>
                  )}
                </div>
              </div>
            </div>
          </div>

          {/* Privacy Assurance Strip */}
          <div
            className="flex items-center gap-2 rounded-xl px-3.5 py-2.5 text-[11px]"
            style={{ backgroundColor: 'var(--surface-subtle)', color: 'var(--ink-muted)' }}
          >
            <ShieldCheck className="h-4 w-4 shrink-0" />
            <span>
              {ko
                ? '100% 로컬 전용 — 자격 증명과 대화 기록은 외부 서버로 전송되지 않습니다.'
                : '100% local-first — credentials and session logs never leave your Mac.'}
            </span>
          </div>
        </div>

        {/* Footer */}
        <div
          className="flex items-center justify-between px-6 py-4"
          style={{ borderTop: '1px solid var(--border)' }}
        >
          <button
            type="button"
            onClick={checkStatus}
            className="inline-flex items-center gap-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
            style={{ color: 'var(--ink-secondary)' }}
          >
            <RefreshCw className={`h-3.5 w-3.5 ${checking ? 'animate-spin' : ''}`} />
            {ko ? '전체 상태 다시 확인' : 'Re-check All'}
          </button>

          <button
            type="button"
            onClick={onClose}
            className="rounded-lg px-4 py-2 text-xs font-semibold transition hover:opacity-90 cursor-pointer"
            style={{
              backgroundColor: 'var(--btn-primary-bg)',
              color: 'var(--btn-primary-ink)',
            }}
          >
            {ko ? '완료' : 'Done'}
          </button>
        </div>
      </div>
    </div>
  );
}

function StatusPill({
  ok,
  okLabel,
  todoLabel,
}: {
  ok: boolean;
  okLabel: string;
  todoLabel: string;
}) {
  return (
    <span
      className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold"
      style={
        ok
          ? { backgroundColor: 'var(--ok-bg)', color: 'var(--ok-ink)' }
          : { backgroundColor: 'var(--warn-bg)', color: 'var(--warn-ink)' }
      }
    >
      {ok && <CheckCircle2 className="h-3 w-3" />}
      <span>{ok ? okLabel : todoLabel}</span>
    </span>
  );
}
