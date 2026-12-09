import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowUpCircle,
  Bell,
  CheckCircle2,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  Globe,
  Keyboard,
  Moon,
  Play,
  Power,
  RefreshCw,
  Send,
  Settings,
  ShieldCheck,
  SlidersHorizontal,
  Sun,
  Terminal,
  Ticket,
  Trash2,
  UserPlus,
  X,
  Zap,
} from 'lucide-react';
import { api } from '../api';
import { TEXT, type Lang } from '../i18n';
import { COUNTRY_OPTIONS, countryLabel } from '../perksMeta';
import type {
  AutoRedeemBankedSettings,
  AutoStart5hSettings,
  MenuBarMode,
  NotificationSettings,
  ServiceStatusItem,
  SetupStatus,
  TelegramStatus,
  UpdateStatus,
} from '../types';
import { formatUserFriendlyError } from '../utils';
import { LogoMark } from './Logo';
import { LazyMarkdownContent } from './LazyMarkdownContent';

export type SettingsTab = 'general' | 'notifications' | 'setup';

interface Props {
  open: boolean;
  initialTab?: SettingsTab;
  autoCheckUpdateSeq?: number;
  lang: Lang;
  dark: boolean;
  privacy: boolean;
  menuBarMode: MenuBarMode;
  syncIntervalMins: number;
  serviceStatus: ServiceStatusItem[];
  notifications: NotificationSettings | null;
  autoStart5h: AutoStart5hSettings | null;
  autoRedeemBanked: AutoRedeemBankedSettings | null;
  autoFailoverCodex: boolean;
  updateStatus: UpdateStatus | null;
  onUpdateStatusChange: (u: UpdateStatus) => void;
  onChangeLang: (lang: Lang) => void;
  onToggleDark: (dark: boolean) => void;
  onTogglePrivacy: (privacy: boolean) => void;
  onChangeMenuBarMode: (mode: MenuBarMode) => Promise<void>;
  onChangeSyncInterval: (mins: number) => Promise<void>;
  onUpdateNotifications: (next: NotificationSettings) => Promise<void>;
  onUpdateAutoStart5h: (next: AutoStart5hSettings) => Promise<void>;
  onUpdateAutoRedeemBanked: (next: AutoRedeemBankedSettings) => Promise<void>;
  onToggleAutoFailoverCodex: (enabled: boolean) => Promise<void>;
  defaultCountry?: string | null;
  resolvedDefaultCountry?: string;
  onChangeDefaultCountry?: (country: string | null) => Promise<void>;
  onClose: () => void;
  onDiscover: () => Promise<void>;
  onOpenAddAccount: () => void;
  onStatusUpdated: (s: SetupStatus) => void;
  onToast: (msg: string) => void;
}

export default function SetupGuideModal({
  open,
  initialTab = 'general',
  autoCheckUpdateSeq = 0,
  lang,
  dark,
  privacy,
  menuBarMode,
  syncIntervalMins,
  serviceStatus,
  notifications,
  autoStart5h,
  autoRedeemBanked,
  autoFailoverCodex,
  updateStatus,
  onUpdateStatusChange,
  onChangeLang,
  onToggleDark,
  onTogglePrivacy,
  onChangeMenuBarMode,
  onChangeSyncInterval,
  onUpdateNotifications,
  onUpdateAutoStart5h,
  onUpdateAutoRedeemBanked,
  onToggleAutoFailoverCodex,
  defaultCountry,
  resolvedDefaultCountry,
  onChangeDefaultCountry,
  onClose,
  onDiscover,
  onOpenAddAccount,
  onStatusUpdated,
  onToast,
}: Props) {
  const ko = lang === 'ko';
  const [activeTab, setActiveTab] = useState<SettingsTab>(initialTab);
  const [status, setStatus] = useState<SetupStatus | null>(null);
  const [checking, setChecking] = useState(false);
  const [installingCli, setInstallingCli] = useState(false);
  const [discovering, setDiscovering] = useState(false);
  const [togglingAutostart, setTogglingAutostart] = useState(false);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [applyingUpdate, setApplyingUpdate] = useState(false);
  const [waitingForRestart, setWaitingForRestart] = useState(false);
  const preUpdateCommitRef = useRef<string | null>(null);
  const [savingNotif, setSavingNotif] = useState(false);
  const [savingRegion, setSavingRegion] = useState(false);
  const [savingAuto5h, setSavingAuto5h] = useState(false);
  const [savingAutoRedeem, setSavingAutoRedeem] = useState(false);
  const [savingFailover, setSavingFailover] = useState(false);
  const [telegram, setTelegram] = useState<TelegramStatus | null>(null);
  const [tgTokenInput, setTgTokenInput] = useState('');
  const [tgBusy, setTgBusy] = useState(false);
  const [tgError, setTgError] = useState<string | null>(null);
  const [liveServiceStatus, setLiveServiceStatus] = useState<ServiceStatusItem[]>(serviceStatus);
  const [checkingServiceStatus, setCheckingServiceStatus] = useState(false);
  const serviceStatusInFlightRef = useRef(false);
  const lastAutoCheckSeq = useRef(0);

  useEffect(() => {
    if (serviceStatus.length > 0) {
      setLiveServiceStatus(serviceStatus);
    }
  }, [serviceStatus]);

  const refreshServiceStatus = useCallback(async () => {
    if (serviceStatusInFlightRef.current) return;
    serviceStatusInFlightRef.current = true;
    setCheckingServiceStatus(true);
    try {
      const items = await api.getServiceStatus();
      if (items.length > 0) {
        setLiveServiceStatus(items);
      }
    } catch {
      // keep existing or show retry
    } finally {
      serviceStatusInFlightRef.current = false;
      setCheckingServiceStatus(false);
    }
  }, []);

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

  const handleCheckUpdate = useCallback(
    async (silent = false) => {
      setCheckingUpdate(true);
      try {
        const u = await api.checkUpdates(true);
        onUpdateStatusChange(u);
        if (!silent) {
          onToast(
            u.update_available
              ? ko
                ? `새 버전(${u.latest_version ? `v${u.latest_version}` : u.latest_commit})이 있습니다!`
                : `Update available (${u.latest_version ? `v${u.latest_version}` : u.latest_commit})!`
              : ko
                ? `최신 버전(v${u.current_version})을 사용 중입니다.`
                : `You are on the latest version (v${u.current_version}).`,
          );
        }
      } catch {
        if (!silent) {
          onToast(ko ? '업데이트 확인 실패' : 'Update check failed');
        }
      } finally {
        setCheckingUpdate(false);
      }
    },
    [ko, onToast, onUpdateStatusChange],
  );

  // Sync active tab whenever modal opens or requested tab changes
  useEffect(() => {
    if (open) {
      setActiveTab(initialTab);
    }
  }, [open, initialTab]);

  // Trigger live check if opened via "Check for Updates…"
  useEffect(() => {
    if (!open) return;
    if (autoCheckUpdateSeq !== lastAutoCheckSeq.current) {
      lastAutoCheckSeq.current = autoCheckUpdateSeq;
      setActiveTab('general');
      handleCheckUpdate(false);
    }
  }, [open, autoCheckUpdateSeq, handleCheckUpdate]);

  const checkStatusRef = useRef(checkStatus);
  checkStatusRef.current = checkStatus;
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const onUpdateStatusChangeRef = useRef(onUpdateStatusChange);
  onUpdateStatusChangeRef.current = onUpdateStatusChange;
  const hasUpdateStatusRef = useRef(Boolean(updateStatus));
  hasUpdateStatusRef.current = Boolean(updateStatus);

  // Fetch setup status + live AI service status + Telegram status ONCE when modal opens
  // (never re-trigger on parent re-renders from inline callbacks like onClose!)
  useEffect(() => {
    if (!open) return;
    checkStatusRef.current();
    refreshServiceStatus();
    api
      .getTelegramStatus()
      .then((tg) => setTelegram(tg))
      .catch(() => {});
    if (!hasUpdateStatusRef.current) {
      api
        .checkUpdates(false)
        .then((u) => onUpdateStatusChangeRef.current(u))
        .catch(() => {});
    }
    const onFocus = () => checkStatusRef.current();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onCloseRef.current();
    };
    window.addEventListener('focus', onFocus);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('focus', onFocus);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [open, refreshServiceStatus]);

  const onToastRef = useRef(onToast);
  onToastRef.current = onToast;

  useEffect(() => {
    if (updateStatus?.current_commit && !preUpdateCommitRef.current) {
      preUpdateCommitRef.current = updateStatus.current_commit;
    }
    if (!updateStatus?.updating && applyingUpdate) {
      setApplyingUpdate(false);
    }
  }, [updateStatus?.current_commit, updateStatus?.updating, applyingUpdate]);

  // Auto-poll Telegram status every 2s (and instantly on window focus!) while waiting for user's 1-tap [Start]
  useEffect(() => {
    if (!open || !telegram?.pairing) return;
    let cancelled = false;
    let inFlight = false;
    const checkPairing = () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      api
        .getTelegramStatus()
        .then((next) => {
          if (cancelled) return;
          setTelegram(next);
          if (next.connected && !next.pairing) {
            onToastRef.current(
              ko
                ? `🎉 텔레그램 연결 완료! (${privacy ? 'Paired' : (next.chat_label ?? next.bot_username ?? 'Paired')})`
                : `🎉 Telegram connected (${privacy ? 'Paired' : (next.chat_label ?? next.bot_username ?? 'Paired')})!`,
            );
          }
        })
        .catch(() => {})
        .finally(() => {
          inFlight = false;
        });
    };
    const id = window.setInterval(checkPairing, 2000);
    window.addEventListener('focus', checkPairing);
    return () => {
      cancelled = true;
      window.clearInterval(id);
      window.removeEventListener('focus', checkPairing);
    };
  }, [open, telegram?.pairing, ko, privacy]);

  useEffect(() => {
    if (!updateStatus?.updating) return;
    let cancelled = false;
    let inFlight = false;
    const id = window.setInterval(() => {
      if (cancelled || inFlight) return;
      inFlight = true;
      api
        .getUpdateStatus()
        .then((u) => {
          if (cancelled) return;
          onUpdateStatusChangeRef.current(u);
          if (!u.updating) {
            setApplyingUpdate(false);
            if (!u.last_error && u.progress?.toLowerCase().includes('restarting')) {
              setWaitingForRestart(true);
            }
          }
        })
        .catch(() => {
          if (!cancelled) {
            setWaitingForRestart(true);
          }
        })
        .finally(() => {
          inFlight = false;
        });
    }, 1000);
    return () => {
      cancelled = true;
      window.clearInterval(id);
    };
  }, [updateStatus?.updating]);

  // Once the backend enters restart phase, poll /api/health until the new build is live and reload
  useEffect(() => {
    if (!waitingForRestart) return;
    let cancelled = false;
    let inFlight = false;
    let sawDisconnect = false;
    let attempts = 0;
    const id = window.setInterval(async () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      attempts += 1;
      if (attempts > 35) {
        window.clearInterval(id);
        setWaitingForRestart(false);
        setApplyingUpdate(false);
        onToastRef.current(
          ko
            ? '재시작 응답이 지연되고 있습니다. 잠시 후 새로고침해 주세요.'
            : 'Restart is taking longer than expected. Please reload shortly.',
        );
        inFlight = false;
        return;
      }
      try {
        const res = await fetch('/api/health', { cache: 'no-store' });
        if (cancelled) return;
        if (!res.ok) {
          sawDisconnect = true;
          return;
        }
        const data = (await res.json()) as { commit?: string; version?: string; ui_ok?: boolean };
        if (cancelled) return;
        const changed =
          preUpdateCommitRef.current != null &&
          data.commit != null &&
          data.commit !== preUpdateCommitRef.current;
        if ((sawDisconnect || changed) && data.ui_ok !== false) {
          window.clearInterval(id);
          window.location.reload();
        }
      } catch {
        sawDisconnect = true;
      } finally {
        inFlight = false;
      }
    }, 800);
    return () => {
      cancelled = true;
      window.clearInterval(id);
    };
  }, [waitingForRestart, ko]);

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

  const handleApplyUpdate = async () => {
    preUpdateCommitRef.current = updateStatus?.current_commit ?? null;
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

  const handleToggleUpdatePref = async (key: 'auto_check' | 'auto_install_releases') => {
    if (!updateStatus) return;
    try {
      const next = !updateStatus.prefs[key];
      const u = await api.setUpdatePrefs({ [key]: next });
      onUpdateStatusChange(u);
      if (key === 'auto_check') {
        onToast(
          next
            ? ko
              ? '백그라운드 자동 업데이트 확인이 켜졌습니다.'
              : 'Background update checks enabled.'
            : ko
              ? '백그라운드 자동 업데이트 확인이 꺼졌습니다.'
              : 'Background update checks paused.',
        );
      } else {
        onToast(
          next
            ? ko
              ? '새 릴리즈 자동 설치가 켜졌습니다.'
              : 'Automatic release installation enabled.'
            : ko
              ? '자동 설치가 꺼졌습니다 (새 버전 알림만 표시).'
              : 'Auto-install disabled (notify only).',
        );
      }
    } catch {
      onToast(ko ? '설정 저장 실패' : 'Failed to save preference');
    }
  };

  const handleChangeRegion = async (val: string) => {
    if (!onChangeDefaultCountry) return;
    setSavingRegion(true);
    try {
      await onChangeDefaultCountry(val || null);
    } catch {
      onToast(ko ? '기본 국가를 저장하지 못했습니다.' : 'Failed to save the default country.');
    } finally {
      setSavingRegion(false);
    }
  };

  const DEFAULT_COUNTDOWN_MINUTES = [60, 30, 15, 5, 1, 0];

  const getEffectiveNotif = (): NotificationSettings => ({
    enabled: notifications?.enabled ?? status?.notifications_enabled ?? true,
    banked_expiry_24h: notifications?.banked_expiry_24h ?? true,
    perk_credit_expiry: notifications?.perk_credit_expiry ?? true,
    renewal_d3: notifications?.renewal_d3 ?? true,
    codex_reset_signal: notifications?.codex_reset_signal ?? true,
    priority_change: notifications?.priority_change ?? true,
    service_outage: notifications?.service_outage ?? true,
    session_recovery: notifications?.session_recovery ?? true,
    session_done: notifications?.session_done ?? true,
    reset_countdown_enabled: notifications?.reset_countdown_enabled ?? true,
    reset_countdown_minutes: notifications?.reset_countdown_minutes ?? DEFAULT_COUNTDOWN_MINUTES,
    unused_quota_warning: notifications?.unused_quota_warning ?? true,
  });

  type BoolNotifKey = Exclude<keyof NotificationSettings, 'reset_countdown_minutes'>;

  const handleNotifFieldToggle = async (key: BoolNotifKey) => {
    const current = getEffectiveNotif();
    const next: NotificationSettings = { ...current, [key]: !current[key] };
    setSavingNotif(true);
    try {
      await onUpdateNotifications(next);
    } catch {
      onToast(ko ? '알림 설정 저장 실패' : 'Failed to save notification setting');
    } finally {
      setSavingNotif(false);
    }
  };

  const auto5hState: AutoStart5hSettings = {
    enabled: autoStart5h?.enabled ?? true,
    active_start_hour: autoStart5h?.active_start_hour ?? 7,
    active_end_hour: autoStart5h?.active_end_hour ?? 22,
    claude: autoStart5h?.claude ?? true,
    antigravity: autoStart5h?.antigravity ?? true,
    codex: autoStart5h?.codex ?? true,
  };

  const handleSaveAuto5h = async (patch: Partial<AutoStart5hSettings>) => {
    setSavingAuto5h(true);
    try {
      await onUpdateAutoStart5h({ ...auto5hState, ...patch });
    } catch {
      onToast(ko ? '5h 자동 시동 설정 저장 실패' : 'Failed to save 5h auto-start settings');
    } finally {
      setSavingAuto5h(false);
    }
  };

  const autoRedeemState: AutoRedeemBankedSettings = {
    enabled: autoRedeemBanked?.enabled ?? true,
    lead_minutes: autoRedeemBanked?.lead_minutes ?? 3,
    claude: autoRedeemBanked?.claude ?? true,
    codex: autoRedeemBanked?.codex ?? true,
  };

  const handleSaveAutoRedeem = async (patch: Partial<AutoRedeemBankedSettings>) => {
    setSavingAutoRedeem(true);
    try {
      await onUpdateAutoRedeemBanked({ ...autoRedeemState, ...patch });
    } catch {
      onToast(ko ? '리셋권 자동 사용 설정 저장 실패' : 'Failed to save auto-redeem settings');
    } finally {
      setSavingAutoRedeem(false);
    }
  };

  const handlePairTelegram = async () => {
    if (!tgTokenInput.trim()) return;
    setTgBusy(true);
    setTgError(null);
    try {
      const st = await api.pairTelegram(tgTokenInput.trim());
      setTelegram(st);
      setTgTokenInput('');
      if (st.pairing && st.deep_link) {
        window.open(st.deep_link, '_blank', 'noopener,noreferrer');
        onToast(
          ko
            ? '텔레그램 봇 확인 완료! 열린 텔레그램에서 [Start] 버튼만 누르면 자동 연결됩니다.'
            : 'Bot verified! Tap [Start] in Telegram to finish automatic pairing.',
        );
      } else if (st.connected) {
        onToast(ko ? '텔레그램 봇이 연결되었습니다!' : 'Telegram bot connected!');
      }
    } catch (e) {
      setTgError(e instanceof Error ? e.message : 'Telegram pairing failed');
    } finally {
      setTgBusy(false);
    }
  };

  const handleUpdateTelegramPatch = async (patch: {
    enabled?: boolean;
    notify_alerts?: boolean;
    notify_sessions?: boolean;
    allow_remote_commands?: boolean;
  }) => {
    setTgBusy(true);
    try {
      const st = await api.updateTelegramSettings(patch);
      setTelegram(st);
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Failed to save Telegram settings');
    } finally {
      setTgBusy(false);
    }
  };

  const handleTestTelegram = async () => {
    setTgBusy(true);
    try {
      await api.testTelegram();
      onToast(ko ? '텔레그램으로 테스트 메시지를 보냈습니다!' : 'Sent test message to Telegram!');
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Telegram test failed');
    } finally {
      setTgBusy(false);
    }
  };

  const handleDisconnectTelegram = async () => {
    setTgBusy(true);
    try {
      const st = await api.disconnectTelegram();
      setTelegram(st);
      onToast(ko ? '텔레그램 연결을 해제했습니다.' : 'Disconnected Telegram bot.');
    } catch (e) {
      onToast(e instanceof Error ? e.message : 'Disconnect failed');
    } finally {
      setTgBusy(false);
    }
  };

  const handleCopyAiTelegramPrompt = async () => {
    const prompt = ko
      ? '내 nocap 앱(http://127.0.0.1:4747)에 텔레그램 봇을 연결해줘. 내가 @BotFather에서 받은 토큰을 알려줄 테니 POST http://127.0.0.1:4747/api/telegram/pair {"bot_token":"<TOKEN>"} 호출해서 deep_link를 열어주고 페어링 완료까지 확인해줘.'
      : 'Connect a Telegram bot to my local nocap app (http://127.0.0.1:4747). I will give you my @BotFather token — call POST http://127.0.0.1:4747/api/telegram/pair with {"bot_token":"<TOKEN>"}, open the returned deep_link, and confirm pairing completes.';
    try {
      await navigator.clipboard.writeText(prompt);
      onToast(
        ko
          ? 'AI 에이전트용 연결 프롬프트를 복사했습니다 — 채팅창에 그대로 붙여넣으세요!'
          : 'Copied AI setup prompt — paste into Claude/Codex/Antigravity!',
      );
    } catch {
      onToast(ko ? '복사 실패' : 'Copy failed');
    }
  };

  const handleToggleCountdownMilestone = async (minute: number) => {
    const current = getEffectiveNotif();
    const exists = current.reset_countdown_minutes.includes(minute);
    const updated = exists
      ? current.reset_countdown_minutes.filter((m) => m !== minute)
      : [...current.reset_countdown_minutes, minute].sort((a, b) => b - a);
    setSavingNotif(true);
    try {
      await onUpdateNotifications({
        ...current,
        reset_countdown_minutes: updated,
      });
    } catch {
      onToast(ko ? '카운트다운 설정 저장 실패' : 'Failed to save countdown setting');
    } finally {
      setSavingNotif(false);
    }
  };

  const formatCheckedAt = (iso: string | null) => {
    if (!iso) return ko ? '아직 확인 안 함' : 'Never checked';
    try {
      const d = new Date(iso);
      return d.toLocaleString(ko ? 'ko-KR' : 'en-US', {
        month: ko ? 'numeric' : 'short',
        day: 'numeric',
        weekday: 'short',
        hour: '2-digit',
        minute: '2-digit',
        hour12: false,
      });
    } catch {
      return iso;
    }
  };

  const installModeLabel = (mode: UpdateStatus['install_mode']) => {
    if (mode === 'app_bundle') return 'macOS App';
    if (mode === 'git_repo') return 'Git Repo';
    return 'Binary';
  };

  const notifState: NotificationSettings = getEffectiveNotif();

  const tabs: Array<{
    id: SettingsTab;
    label: string;
    icon: typeof SlidersHorizontal;
    dot?: 'ok' | 'warn';
  }> = [
    {
      id: 'general',
      label: ko ? '일반 · 업데이트' : 'General & Updates',
      icon: SlidersHorizontal,
      dot: updateStatus?.update_available ? 'ok' : undefined,
    },
    {
      id: 'notifications',
      label: ko ? '알림' : 'Notifications',
      icon: Bell,
    },
    {
      id: 'setup',
      label: ko ? '연동 · 권한' : 'Accounts & CLI',
      icon: ShieldCheck,
      dot: status && status.accounts_count === 0 ? 'warn' : undefined,
    },
  ];

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-xs"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={ko ? '설정' : 'Settings'}
        className="flex max-h-[90vh] w-full max-w-xl flex-col overflow-hidden rounded-2xl border shadow-2xl"
        style={{ backgroundColor: 'var(--surface)', borderColor: 'var(--border)' }}
      >
        {/* Header */}
        <div
          className="px-6 pt-5 pb-3"
          style={{ borderBottom: '1px solid var(--border)' }}
        >
          <div className="flex items-start justify-between gap-3">
            <div className="flex items-center gap-3">
              <LogoMark size={32} className="shrink-0" />
              <div>
                <div className="flex flex-wrap items-center gap-2">
                  <h2 className="flex items-center gap-1.5 text-base font-bold tracking-tight">
                    <Settings className="h-4 w-4 opacity-75" />
                    {ko ? '설정' : 'Settings'}
                  </h2>
                  {updateStatus && (
                    <span
                      className="rounded-full px-2 py-0.5 font-mono-num text-[10px] font-medium"
                      style={{
                        backgroundColor: 'var(--surface-subtle)',
                        color: 'var(--ink-secondary)',
                        border: '1px solid var(--border)',
                      }}
                    >
                      v{updateStatus.current_version} · {updateStatus.current_commit}
                    </span>
                  )}
                </div>
                <p className="mt-0.5 text-xs" style={{ color: 'var(--ink-secondary)' }}>
                  {ko
                    ? '업데이트, 알림 규칙, 계정 연동 및 macOS 환경설정을 한 곳에서 관리합니다.'
                    : 'Manage updates, notification rules, account connections, and macOS preferences.'}
                </p>
              </div>
            </div>

            <button
              type="button"
              onClick={onClose}
              aria-label={ko ? '닫기' : 'Close'}
              className="rounded-lg p-1.5 transition hover:opacity-70 cursor-pointer"
              style={{ color: 'var(--ink-muted)' }}
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          {/* Segmented Tab Switcher */}
          <div
            role="tablist"
            className="mt-4 grid grid-cols-3 gap-1 rounded-xl p-1"
            style={{
              backgroundColor: 'var(--surface-subtle)',
              border: '1px solid var(--border)',
            }}
          >
            {tabs.map((tab) => {
              const Icon = tab.icon;
              const active = activeTab === tab.id;
              return (
                <button
                  key={tab.id}
                  role="tab"
                  type="button"
                  aria-selected={active}
                  onClick={() => setActiveTab(tab.id)}
                  className="relative flex items-center justify-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-semibold transition cursor-pointer"
                  style={
                    active
                      ? {
                          backgroundColor: 'var(--surface)',
                          color: 'var(--ink)',
                          boxShadow: '0 1px 2px rgba(0,0,0,0.06)',
                        }
                      : { color: 'var(--ink-secondary)' }
                  }
                >
                  <Icon className="h-3.5 w-3.5 shrink-0" />
                  <span className="truncate">{tab.label}</span>
                  {tab.dot && (
                    <span
                      className="h-1.5 w-1.5 shrink-0 rounded-full"
                      style={{
                        backgroundColor:
                          tab.dot === 'ok' ? 'var(--ok-ink)' : 'var(--warn-ink)',
                      }}
                    />
                  )}
                </button>
              );
            })}
          </div>
        </div>

        {/* Tab Body */}
        <div className="flex-1 space-y-3 overflow-y-auto p-6">
          {/* TAB 1: General & Updates */}
          {activeTab === 'general' && (
            <>
              {/* Software Updates Card */}
              <div
                className="rounded-xl border p-4"
                style={{
                  borderColor: updateStatus?.update_available ? 'var(--ok-ink)' : 'var(--border)',
                  backgroundColor: 'var(--surface-subtle)',
                }}
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="flex items-start gap-3">
                    <div
                      className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                      style={{
                        backgroundColor: 'var(--surface)',
                        border: '1px solid var(--border)',
                      }}
                    >
                      <ArrowUpCircle className="h-4 w-4" />
                    </div>
                    <div>
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-xs font-bold">
                          {ko ? '소프트웨어 업데이트' : 'Software Updates'}
                        </span>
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
                                  : 'Update available'
                            }
                          />
                        )}
                      </div>
                      <p className="mt-1 text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                        {updateStatus ? (
                          <>
                            <span className="font-mono-num">
                              v{updateStatus.current_version} ({updateStatus.current_commit})
                            </span>
                            {' · '}
                            <span>{installModeLabel(updateStatus.install_mode)}</span>
                            {' · '}
                            <span>
                              {ko ? '마지막 확인: ' : 'Last checked: '}
                              {formatCheckedAt(updateStatus.checked_at)}
                            </span>
                          </>
                        ) : ko ? (
                          '버전 정보를 불러오는 중...'
                        ) : (
                          'Loading version info...'
                        )}
                      </p>
                    </div>
                  </div>
                </div>

                {updateStatus?.update_available && updateStatus.release_notes && (
                  <div
                    className="mt-3 max-h-44 overflow-y-auto rounded-lg border px-3.5 py-2.5"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border)',
                    }}
                  >
                    <LazyMarkdownContent text={updateStatus.release_notes} compact />
                  </div>
                )}

                {updateStatus?.progress && (
                  <p
                    className="mt-2.5 font-mono-num text-[11px] font-medium"
                    style={{ color: 'var(--ok-ink)' }}
                  >
                    {updateStatus.progress}
                  </p>
                )}

                {updateStatus?.last_error && (() => {
                  const fe = formatUserFriendlyError(updateStatus.last_error, lang);
                  return (
                    <p
                      className="mt-2 text-[11px]"
                      style={{ color: 'var(--danger-ink)' }}
                      title={updateStatus.last_error}
                    >
                      {fe.hint ? `${fe.title} — ${fe.hint}` : fe.title}
                    </p>
                  );
                })()}

                <div className="mt-3 flex flex-wrap items-center gap-2">
                  {updateStatus?.update_available && updateStatus.can_self_update && (
                    <button
                      type="button"
                      disabled={applyingUpdate || updateStatus.updating || waitingForRestart}
                      onClick={handleApplyUpdate}
                      className="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-50"
                      style={{
                        backgroundColor: 'var(--btn-primary-bg)',
                        color: 'var(--btn-primary-ink)',
                      }}
                    >
                      <ArrowUpCircle className="h-3.5 w-3.5" />
                      {waitingForRestart
                        ? ko
                          ? 'nocap 재시작 중...'
                          : 'Restarting nocap...'
                        : applyingUpdate || updateStatus.updating
                          ? ko
                            ? '업데이트 설치 중...'
                            : 'Installing Update...'
                          : ko
                            ? '지금 업데이트 & 재시작'
                            : 'Update & Restart'}
                    </button>
                  )}

                  <button
                    type="button"
                    disabled={checkingUpdate || Boolean(updateStatus?.updating) || waitingForRestart}
                    onClick={() => handleCheckUpdate(false)}
                    className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-50"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border-strong)',
                      color: 'var(--ink)',
                    }}
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${checkingUpdate ? 'animate-spin' : ''}`} />
                    {checkingUpdate
                      ? ko
                        ? '확인 중...'
                        : 'Checking...'
                      : ko
                        ? '지금 업데이트 확인'
                        : 'Check for Updates'}
                  </button>

                  <a
                    href={
                      updateStatus?.release_url ||
                      'https://github.com/hyukkyulee-samwon/nocap/releases'
                    }
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    <ExternalLink className="h-3 w-3" />
                    GitHub Releases
                  </a>
                </div>

                {/* Auto-Update Toggles */}
                {updateStatus && (
                  <div
                    className="mt-3.5 space-y-2.5 border-t pt-3"
                    style={{ borderColor: 'var(--border)' }}
                  >
                    <ToggleRow
                      title={ko ? '백그라운드 자동 확인 (6시간마다)' : 'Auto-check every 6 hours'}
                      description={
                        ko
                          ? 'GitHub Releases에서 새 버전을 주기적으로 확인합니다.'
                          : 'Periodically checks GitHub Releases for new versions.'
                      }
                      checked={updateStatus.prefs.auto_check}
                      onChange={() => handleToggleUpdatePref('auto_check')}
                    />
                    <ToggleRow
                      title={ko ? '새 릴리즈 자동 설치' : 'Auto-install GitHub releases'}
                      description={
                        ko
                          ? '정식 릴리즈가 올라오면 다운로드 후 자동으로 업데이트·재시작합니다.'
                          : 'Automatically downloads and installs tagged GitHub releases.'
                      }
                      checked={updateStatus.prefs.auto_install_releases}
                      onChange={() => handleToggleUpdatePref('auto_install_releases')}
                    />
                  </div>
                )}
              </div>

              {/* macOS Startup & Menu Bar Display Mode */}
              {status?.is_macos !== false && (
                <div
                  className="space-y-3 rounded-xl border p-4"
                  style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
                >
                  {status?.is_macos && (
                    <div className="flex items-center justify-between gap-3">
                      <div className="flex items-center gap-3">
                        <div
                          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                          style={{
                            backgroundColor: 'var(--surface)',
                            border: '1px solid var(--border)',
                          }}
                        >
                          <Power className="h-4 w-4" />
                        </div>
                        <div>
                          <div className="text-xs font-bold">
                            {ko ? 'macOS 로그인 시 자동 실행' : 'Launch at Login'}
                          </div>
                          <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                            {ko
                              ? 'Mac 재부팅 후에도 nocap이 메뉴바에서 자동으로 시작됩니다.'
                              : 'Starts nocap automatically in your macOS menu bar on login.'}
                          </p>
                        </div>
                      </div>
                      <ToggleSwitch
                        checked={Boolean(status.launch_at_login)}
                        disabled={togglingAutostart}
                        onChange={handleToggleAutostart}
                        ariaLabel={ko ? 'macOS 로그인 시 자동 실행' : 'Launch at Login'}
                      />
                    </div>
                  )}

                  {/* Menu Bar Display Format */}
                  <div
                    className={status?.is_macos ? 'border-t pt-3' : ''}
                    style={{ borderColor: 'var(--border)' }}
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div>
                        <div className="text-xs font-medium">
                          {ko ? '메뉴바 표시 형식' : 'Menu Bar Display'}
                        </div>
                        <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                          {menuBarMode === 'urgent_reset'
                            ? ko
                              ? '가장 임박한 주간 리셋 또는 리셋권 만료까지 남은 시간 (예: L 1d14h)'
                              : 'Countdown to the soonest weekly reset or banked expiry (e.g. L 1d14h)'
                            : menuBarMode === 'providers'
                              ? ko
                                ? '서비스별 평균 잔여량 표시 (C Codex · L Claude · A Antigravity)'
                                : 'Per-service remaining % (C Codex · L Claude · A Antigravity)'
                              : menuBarMode === 'cook_first'
                                ? ko
                                  ? '1순위 소진 계정의 잔여량 % 표시 (예: #1 68%)'
                                  : 'Remaining % of your #1 burn-priority account (e.g. #1 68%)'
                                : ko
                                  ? '전체 활성 계정의 가중 통합 잔여량 % 표시 (예: 82%)'
                                  : 'Capacity-weighted overall remaining % across active accounts'}
                        </p>
                      </div>
                      <div
                        className="flex flex-wrap items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                        style={{
                          backgroundColor: 'var(--surface)',
                          border: '1px solid var(--border)',
                        }}
                      >
                        {(
                          [
                            { id: 'overall', label: ko ? '통합 %' : 'Overall %' },
                            { id: 'providers', label: ko ? '서비스별' : 'C·L·A' },
                            { id: 'cook_first', label: '#1' },
                            { id: 'urgent_reset', label: ko ? '리셋 타이머' : 'Timer' },
                          ] as const
                        ).map((opt) => (
                          <button
                            key={opt.id}
                            type="button"
                            onClick={() => onChangeMenuBarMode(opt.id)}
                            className="rounded-md px-2 py-1 font-semibold transition cursor-pointer"
                            style={
                              menuBarMode === opt.id
                                ? {
                                    backgroundColor: 'var(--btn-primary-bg)',
                                    color: 'var(--btn-primary-ink)',
                                  }
                                : { color: 'var(--ink-secondary)' }
                            }
                          >
                            {opt.label}
                          </button>
                        ))}
                      </div>
                    </div>

                    {/* Background Quota Sync Interval (5 / 10 / 15 / 30 min) */}
                    <div
                      className="flex flex-wrap items-center justify-between gap-2 border-t pt-3"
                      style={{ borderColor: 'var(--border)' }}
                    >
                      <div className="min-w-0">
                        <div className="text-xs font-semibold">
                          {ko ? '자동 동기화 주기' : 'Background Sync Interval'}
                        </div>
                        <div className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                          {ko
                            ? 'API 부하를 줄이면서 전 기기 쿼터·ROI 델타를 자동 동기화 (기본 10분 · 수동 새로고침은 언제든 즉시)'
                            : 'Balances API rate-limit safety and cross-device quota/ROI sync (default 10m; manual Refresh is always instant)'}
                        </div>
                      </div>
                      <div
                        className="inline-flex shrink-0 items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                        style={{
                          backgroundColor: 'var(--surface)',
                          border: '1px solid var(--border)',
                        }}
                      >
                        {([5, 10, 15, 30] as const).map((mins) => (
                          <button
                            key={mins}
                            type="button"
                            onClick={() => onChangeSyncInterval(mins)}
                            className="rounded-md px-2 py-1 font-mono-num font-semibold transition cursor-pointer"
                            style={
                              syncIntervalMins === mins
                                ? {
                                    backgroundColor: 'var(--btn-primary-bg)',
                                    color: 'var(--btn-primary-ink)',
                                  }
                                : { color: 'var(--ink-secondary)' }
                            }
                          >
                            {ko ? `${mins}분` : `${mins}m`}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>
                </div>
              )}

              {/* 5h Session Timer Auto-Start (All 3 Providers) */}
              <div
                className="rounded-xl border p-4"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="flex items-start gap-3">
                    <div
                      className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                      style={{
                        backgroundColor: 'var(--surface)',
                        border: '1px solid var(--border)',
                      }}
                    >
                      <Play className="h-3.5 w-3.5 fill-current" />
                    </div>
                    <div>
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-xs font-bold">
                          {ko ? '5시간 세션 타이머 자동 시동' : 'Auto-Start 5h Session Timer'}
                        </span>
                        <StatusPill
                          ok={auto5hState.enabled}
                          okLabel={ko ? '자동 켜짐' : 'Auto ON'}
                          todoLabel={ko ? '수동만' : 'Manual only'}
                        />
                      </div>
                      <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                        {ko
                          ? '맥이 켜져 있는 동안 5h 창이 100%로 멈춰 있으면 최소 프롬프트(1~10 tok · 세션 기록 미저장)를 자동 전송해 리셋 시계를 바로 시작합니다. (주간 한도 0%일 때는 건너뜀 · 수동 ▶ 5h 시동 상시 가능)'
                          : 'Whenever your Mac is awake and a 5h rolling window sits idle at 100%, sends a tiny 1-token ephemeral ping to start the reset clock immediately (skips when weekly quota is 0%).'}
                      </p>
                      <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-muted)]">
                        {ko
                          ? '5시간 세션 한도가 있는 계정에만 적용됩니다 (Claude Ultra $200 등 주간 전용 플랜은 자동 제외)'
                          : 'Applies only to accounts with a 5-hour limit (weekly-only plans like Claude Ultra $200 are excluded)'}
                      </p>
                    </div>
                  </div>
                  <ToggleSwitch
                    checked={auto5hState.enabled}
                    disabled={savingAuto5h}
                    onChange={() => handleSaveAuto5h({ enabled: !auto5hState.enabled })}
                    ariaLabel={ko ? '5시간 세션 타이머 자동 시동' : 'Auto-Start 5h Session Timer'}
                  />
                </div>

                {auto5hState.enabled && (
                  <div
                    className="mt-3.5 border-t pt-3"
                    style={{ borderColor: 'var(--border)' }}
                  >
                    {/* Per-Provider Toggles */}
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="text-xs font-semibold">
                        {ko ? '대상 서비스' : 'Providers'}
                      </span>
                      <div className="flex flex-wrap items-center gap-1.5">
                        {(
                          [
                            { key: 'claude', label: 'Claude', dot: '#d97706' },
                            { key: 'antigravity', label: 'Antigravity', dot: '#2563eb' },
                            { key: 'codex', label: ko ? 'Codex (5h 플랜)' : 'Codex (5h plans)', dot: '#10b981' },
                          ] as const
                        ).map((p) => {
                          const on = auto5hState[p.key];
                          return (
                            <button
                              key={p.key}
                              type="button"
                              disabled={savingAuto5h}
                              onClick={() => handleSaveAuto5h({ [p.key]: !on })}
                              className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition cursor-pointer disabled:opacity-50"
                              style={
                                on
                                  ? {
                                      backgroundColor: 'var(--btn-primary-bg)',
                                      borderColor: 'var(--btn-primary-bg)',
                                      color: 'var(--btn-primary-ink)',
                                    }
                                  : {
                                      backgroundColor: 'var(--surface)',
                                      borderColor: 'var(--border)',
                                      color: 'var(--ink-muted)',
                                    }
                              }
                            >
                              <span
                                className="h-1.5 w-1.5 rounded-full"
                                style={{ backgroundColor: on ? 'currentColor' : p.dot }}
                              />
                              {p.label}
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                )}
              </div>

              {/* Expiring Banked Reset Auto-Redeem (Claude + Codex) */}
              <div
                className="rounded-xl border p-4"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="flex items-start gap-3">
                    <div
                      className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                      style={{
                        backgroundColor: 'var(--surface)',
                        border: '1px solid var(--border)',
                      }}
                    >
                      <Ticket className="h-3.5 w-3.5" />
                    </div>
                    <div>
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-xs font-bold">
                          {ko ? '만료 직전 리셋권 자동 사용' : 'Auto-Redeem Expiring Banked Resets'}
                        </span>
                        <StatusPill
                          ok={autoRedeemState.enabled}
                          okLabel={ko ? `${autoRedeemState.lead_minutes}분 전 자동` : `Auto -${autoRedeemState.lead_minutes}m`}
                          todoLabel={ko ? '수동만' : 'Manual only'}
                        />
                      </div>
                      <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                        {ko
                          ? `미사용 API 리셋권이 만료 ${autoRedeemState.lead_minutes}분 전에도 남아 있으면 최신 상태를 다시 조회해, 해당 리셋권이 초기화하는 창에 사용량이 1% 이상 있을 때만 자동으로 발동합니다(0%면 스킵 · 결과는 macOS/텔레그램 알림).`
                          : `When an unused Claude/Codex API banked reset is within ${autoRedeemState.lead_minutes}m of expiry, performs a fresh sync and redeems it automatically if any covered window has ≥1% usage (skips at 0%).`}
                      </p>
                      <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-muted)]">
                        {ko
                          ? '발동 30분 전부터 Mac 유휴 절전을 자동 방지합니다 (단, 노트북 덮개 닫힘 등 완전 잠자기 상태에서는 실행 불가)'
                          : 'Automatically prevents Mac idle sleep 30m before scheduled auto-redeem (cannot wake a closed-lid sleeping laptop)'}
                      </p>
                    </div>
                  </div>
                  <ToggleSwitch
                    checked={autoRedeemState.enabled}
                    disabled={savingAutoRedeem}
                    onChange={() => handleSaveAutoRedeem({ enabled: !autoRedeemState.enabled })}
                    ariaLabel={ko ? '만료 직전 리셋권 자동 사용' : 'Auto-Redeem Expiring Banked Resets'}
                  />
                </div>

                {autoRedeemState.enabled && (
                  <div
                    className="mt-3.5 space-y-2.5 border-t pt-3"
                    style={{ borderColor: 'var(--border)' }}
                  >
                    {/* Lead Minutes Selector */}
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="text-xs font-semibold">
                        {ko ? '자동 발동 시점' : 'Trigger Before Expiry'}
                      </span>
                      <div
                        className="inline-flex rounded-lg border p-0.5 text-[11px]"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border)',
                        }}
                      >
                        {([3, 5, 10, 15, 30] as const).map((mins) => (
                          <button
                            key={mins}
                            type="button"
                            disabled={savingAutoRedeem}
                            onClick={() => handleSaveAutoRedeem({ lead_minutes: mins })}
                            className="rounded-md px-2 py-1 font-mono-num font-semibold transition cursor-pointer disabled:opacity-50"
                            style={
                              autoRedeemState.lead_minutes === mins
                                ? {
                                    backgroundColor: 'var(--btn-primary-bg)',
                                    color: 'var(--btn-primary-ink)',
                                  }
                                : { color: 'var(--ink-secondary)' }
                            }
                          >
                            {ko ? `${mins}분 전` : `-${mins}m`}
                          </button>
                        ))}
                      </div>
                    </div>

                    {/* Per-Provider Toggles */}
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="text-xs font-semibold">
                        {ko ? '대상 서비스' : 'Providers'}
                      </span>
                      <div className="flex flex-wrap items-center gap-1.5">
                        {(
                          [
                            { key: 'claude', label: 'Claude', dot: '#d97706' },
                            { key: 'codex', label: 'Codex', dot: '#10b981' },
                          ] as const
                        ).map((p) => {
                          const on = autoRedeemState[p.key];
                          return (
                            <button
                              key={p.key}
                              type="button"
                              disabled={savingAutoRedeem}
                              onClick={() => handleSaveAutoRedeem({ [p.key]: !on })}
                              className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition cursor-pointer disabled:opacity-50"
                              style={
                                on
                                  ? {
                                      backgroundColor: 'var(--btn-primary-bg)',
                                      borderColor: 'var(--btn-primary-bg)',
                                      color: 'var(--btn-primary-ink)',
                                    }
                                  : {
                                      backgroundColor: 'var(--surface)',
                                      borderColor: 'var(--border)',
                                      color: 'var(--ink-muted)',
                                    }
                              }
                            >
                              <span
                                className="h-1.5 w-1.5 rounded-full"
                                style={{ backgroundColor: on ? 'currentColor' : p.dot }}
                              />
                              {p.label}
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                )}
              </div>

              {/* Codex 0% Auto-Failover */}
              <div
                className="rounded-xl border p-4"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="flex items-start gap-3">
                    <div
                      className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                      style={{
                        backgroundColor: 'var(--surface)',
                        border: '1px solid var(--border)',
                      }}
                    >
                      <Zap className="h-3.5 w-3.5" />
                    </div>
                    <div>
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-xs font-bold">
                          {ko ? 'Codex 0% 도달 시 자동 페일오버' : 'Codex 0% Auto-Failover'}
                        </span>
                        <StatusPill
                          ok={autoFailoverCodex}
                          okLabel={ko ? '자동 전환 ON' : 'Auto ON'}
                          todoLabel={ko ? '수동' : 'Manual'}
                        />
                      </div>
                      <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                        {ko
                          ? '현재 활성 Codex CLI 계정이 0%에 도달하면 여분이 남은 다음 Codex 계정으로 ~/.codex/auth.json을 자동 전환하고 백그라운드 서버를 재시작합니다. (터미널에서 nocap run으로 1순위 자동 실행도 가능)'
                          : 'When your active Codex CLI account hits 0%, automatically switches ~/.codex/auth.json to the best spare Codex account and restarts the local Codex daemon (or run `nocap run` in terminal).'}
                      </p>
                    </div>
                  </div>
                  <ToggleSwitch
                    checked={autoFailoverCodex}
                    disabled={savingFailover}
                    onChange={async () => {
                      setSavingFailover(true);
                      try {
                        await onToggleAutoFailoverCodex(!autoFailoverCodex);
                      } finally {
                        setSavingFailover(false);
                      }
                    }}
                    ariaLabel={ko ? 'Codex 0% 도달 시 자동 페일오버' : 'Codex 0% Auto-Failover'}
                  />
                </div>
              </div>

              {/* Live AI Provider Status Strip */}
              <div
                className="flex flex-wrap items-center justify-between gap-2 rounded-xl border px-4 py-3"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <span className="text-xs font-bold">
                  {ko ? 'AI 서비스 실시간 상태' : 'Live AI Service Status'}
                </span>
                <div className="flex flex-wrap items-center gap-2">
                  {liveServiceStatus.length === 0 ? (
                    checkingServiceStatus ? (
                      <span className="text-[11px]" style={{ color: 'var(--ink-muted)' }}>
                        {ko ? '상태 확인 중...' : 'Checking status...'}
                      </span>
                    ) : (
                      <button
                        type="button"
                        onClick={refreshServiceStatus}
                        className="rounded-md border px-2 py-0.5 text-[11px] font-medium transition hover:opacity-80 cursor-pointer"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border)',
                          color: 'var(--ink-secondary)',
                        }}
                      >
                        {ko ? '다시 확인' : 'Retry'}
                      </button>
                    )
                  ) : (
                    <>
                      {liveServiceStatus.map((item) => {
                        const ok = item.indicator === 'none';
                        const bad = item.indicator === 'major' || item.indicator === 'critical';
                        const dot = ok
                          ? '#16a34a'
                          : bad
                            ? '#dc2626'
                            : item.indicator === 'minor'
                              ? '#d97706'
                              : '#a1a1aa';
                        return (
                          <a
                            key={item.name}
                            href={item.url}
                            target="_blank"
                            rel="noreferrer"
                            title={item.description}
                            className="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11px] font-medium transition hover:opacity-80"
                            style={{
                              backgroundColor: 'var(--surface)',
                              borderColor: 'var(--border)',
                              color: 'var(--ink-secondary)',
                            }}
                          >
                            <span
                              className="h-1.5 w-1.5 rounded-full"
                              style={{ backgroundColor: dot }}
                            />
                            <span>{item.name}</span>
                          </a>
                        );
                      })}
                      <button
                        type="button"
                        onClick={refreshServiceStatus}
                        disabled={checkingServiceStatus}
                        title={ko ? '실시간 상태 새로고침' : 'Refresh live status'}
                        className="inline-flex h-5 w-5 items-center justify-center rounded-full border transition hover:opacity-80 cursor-pointer disabled:opacity-50"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border)',
                          color: 'var(--ink-muted)',
                        }}
                      >
                        <RefreshCw className={`h-2.5 w-2.5 ${checkingServiceStatus ? 'animate-spin' : ''}`} />
                      </button>
                    </>
                  )}
                </div>
              </div>

              {/* Appearance & Preferences */}
              <div
                className="space-y-3 rounded-xl border p-4"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="text-xs font-bold">
                  {ko ? '화면 · 언어 · 프라이버시' : 'Appearance & Privacy'}
                </div>

                {/* Language */}
                <div className="flex items-center justify-between gap-3">
                  <div className="flex items-center gap-2 text-xs">
                    <Globe className="h-3.5 w-3.5" style={{ color: 'var(--ink-muted)' }} />
                    <span>{ko ? '표시 언어' : 'Language'}</span>
                  </div>
                  <div
                    className="flex items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                    style={{
                      backgroundColor: 'var(--surface)',
                      border: '1px solid var(--border)',
                    }}
                  >
                    {(
                      [
                        { id: 'ko', label: '한국어' },
                        { id: 'en', label: 'English' },
                      ] as const
                    ).map((opt) => (
                      <button
                        key={opt.id}
                        type="button"
                        onClick={() => onChangeLang(opt.id)}
                        className="rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
                        style={
                          lang === opt.id
                            ? {
                                backgroundColor: 'var(--btn-primary-bg)',
                                color: 'var(--btn-primary-ink)',
                              }
                            : { color: 'var(--ink-secondary)' }
                        }
                      >
                        {opt.label}
                      </button>
                    ))}
                  </div>
                </div>

                {/* Theme */}
                <div className="flex items-center justify-between gap-3">
                  <div className="flex items-center gap-2 text-xs">
                    {dark ? (
                      <Moon className="h-3.5 w-3.5" style={{ color: 'var(--ink-muted)' }} />
                    ) : (
                      <Sun className="h-3.5 w-3.5" style={{ color: 'var(--ink-muted)' }} />
                    )}
                    <span>{ko ? '테마' : 'Theme'}</span>
                  </div>
                  <div
                    className="flex items-center gap-0.5 rounded-lg p-0.5 text-[11px]"
                    style={{
                      backgroundColor: 'var(--surface)',
                      border: '1px solid var(--border)',
                    }}
                  >
                    <button
                      type="button"
                      onClick={() => onToggleDark(false)}
                      className="inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
                      style={
                        !dark
                          ? {
                              backgroundColor: 'var(--btn-primary-bg)',
                              color: 'var(--btn-primary-ink)',
                            }
                          : { color: 'var(--ink-secondary)' }
                      }
                    >
                      <Sun className="h-3 w-3" />
                      {ko ? '라이트' : 'Light'}
                    </button>
                    <button
                      type="button"
                      onClick={() => onToggleDark(true)}
                      className="inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-semibold transition cursor-pointer"
                      style={
                        dark
                          ? {
                              backgroundColor: 'var(--btn-primary-bg)',
                              color: 'var(--btn-primary-ink)',
                            }
                          : { color: 'var(--ink-secondary)' }
                      }
                    >
                      <Moon className="h-3 w-3" />
                      {ko ? '다크' : 'Dark'}
                    </button>
                  </div>
                </div>

                {/* Privacy Mode */}
                <div
                  className="border-t pt-3"
                  style={{ borderColor: 'var(--border)' }}
                >
                  <ToggleRow
                    icon={privacy ? EyeOff : Eye}
                    title={ko ? '프라이버시 모드 (이메일·경로 숨김)' : 'Privacy Mode (Mask emails & paths)'}
                    description={
                      ko
                        ? '화면 공유나 스크린샷 시 이메일, 계정명, 프로젝트 경로를 마스킹합니다.'
                        : 'Hides emails, account identifiers, and project paths for screen sharing.'
                    }
                    checked={privacy}
                    onChange={() => onTogglePrivacy(!privacy)}
                  />
                </div>

                <div className="flex flex-wrap items-center justify-between gap-3 border-t border-(--border) pt-3">
                  <div className="min-w-0 flex-1 basis-48">
                    <label htmlFor="settings-default-country" className="text-xs font-medium">
                      {ko ? '구독 혜택 기본 국가' : 'Default Country / Region'}
                    </label>
                    <p id="settings-default-country-hint" className="mt-0.5 text-[11px] leading-snug text-(--ink-secondary)">
                      {ko
                        ? '계정별 국가는 계정 편집 또는 혜택에서 변경할 수 있습니다.'
                        : 'Override this for individual accounts in Edit Account or Perks.'}
                    </p>
                  </div>
                  <select
                    id="settings-default-country"
                    aria-describedby="settings-default-country-hint"
                    className="max-w-full rounded-lg border border-(--border) bg-(--surface) px-2 py-1 text-xs text-(--ink) disabled:opacity-50"
                    value={defaultCountry ?? ''}
                    disabled={savingRegion || !onChangeDefaultCountry}
                    onChange={(e) => handleChangeRegion(e.currentTarget.value)}
                  >
                    <option value="">
                      {TEXT[lang].regionAuto}{resolvedDefaultCountry && ` · ${countryLabel(resolvedDefaultCountry, lang)}`}
                    </option>
                    {COUNTRY_OPTIONS.map(({ code }) => (
                      <option key={code} value={code}>{countryLabel(code, lang)}</option>
                    ))}
                  </select>
                </div>
              </div>
            </>
          )}

          {/* TAB 2: Notifications */}
          {activeTab === 'notifications' && (
            <>
              <div
                className="rounded-xl border p-4"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-center justify-between gap-3">
                  <div className="flex items-center gap-3">
                    <div
                      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                      style={{
                        backgroundColor: 'var(--surface)',
                        border: '1px solid var(--border)',
                      }}
                    >
                      <Bell className="h-4 w-4" />
                    </div>
                    <div>
                      <div className="flex items-center gap-2">
                        <span className="text-xs font-bold">
                          {ko ? 'macOS 알림 사용' : 'Enable macOS Notifications'}
                        </span>
                        <StatusPill
                          ok={notifState.enabled}
                          okLabel={ko ? '켜짐' : 'Enabled'}
                          todoLabel={ko ? '꺼짐' : 'Muted'}
                        />
                      </div>
                      <p className="mt-0.5 text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                        {ko
                          ? '공식 글로벌 리셋 예고, 소진 1순위 변경, 서비스 장애, 리셋권 만료·지급을 배너로 즉시 알려드립니다.'
                          : 'Receive native macOS alerts for global resets, #1 priority changes, outages, and expiring resets.'}
                      </p>
                    </div>
                  </div>
                  <ToggleSwitch
                    checked={notifState.enabled}
                    disabled={savingNotif}
                    onChange={() => handleNotifFieldToggle('enabled')}
                    ariaLabel={ko ? 'macOS 알림 사용' : 'Enable macOS Notifications'}
                  />
                </div>
              </div>

              <div
                className={`space-y-3 rounded-xl border p-4 transition-opacity ${
                  notifState.enabled ? 'opacity-100' : 'opacity-50'
                }`}
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="text-xs font-bold">
                  {ko ? '중요 변경 · 리셋 알림 항목' : 'Important Changes & Alert Rules'}
                </div>

                <ToggleRow
                  title={
                    ko
                      ? '🚨 공식 글로벌 리셋 예고 · 2시간 전 리마인더'
                      : '🚨 Official Global Reset announcements (+2h reminder)'
                  }
                  description={
                    ko
                      ? 'Codex(@thsottiaux)·Antigravity(@_mohansolo)·Claude(@ClaudeDevs) 공식 리셋 예고 감지 즉시 로컬 시간과 함께 알리고, 2시간 전 한 번 더 알려드립니다.'
                      : 'Alerts immediately in your local timezone when Codex, Antigravity, or Claude announces a global reset, plus a 2h final reminder.'
                  }
                  checked={notifState.codex_reset_signal}
                  disabled={savingNotif || !notifState.enabled}
                  onChange={() => handleNotifFieldToggle('codex_reset_signal')}
                />

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={
                      ko
                        ? '🔥 소진 우선순위 1순위 변경 알림'
                        : '🔥 #1 Burn Priority shift alert'
                    }
                    description={
                      ko
                        ? '글로벌 리셋 예고·임박한 만료·5h 병목 등으로 지금 최우선으로 소진할 #1 계정이 바뀌면 바로 알려드립니다.'
                        : 'Notifies you when the #1 account to burn first switches due to a reset announcement, expiry cliff, or bottleneck.'
                    }
                    checked={notifState.priority_change}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('priority_change')}
                  />
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={
                      ko
                        ? '✅ 에이전트 작업 완료 알림 (Claude · Codex · Antigravity)'
                        : '✅ Agent session finished alert (Claude · Codex · Antigravity)'
                    }
                    description={
                      ko
                        ? '실행 중이던 코딩 에이전트 세션이 응답을 마치면 배너(및 텔레그램)로 바로 알려주고 클릭 시 세션 탭으로 이동합니다.'
                        : 'Alerts you when an active coding agent session finishes working; click to jump straight to the Sessions tab.'
                    }
                    checked={notifState.session_done ?? true}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('session_done')}
                  />
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={
                      ko
                        ? '⚠️ AI 서비스 장애 · 복구 알림'
                        : '⚠️ AI service outage & recovery alerts'
                    }
                    description={
                      ko
                        ? 'OpenAI · Claude · Google Gemini 서버에 장애가 발생하거나 정상 복구되면 즉시 알려드립니다.'
                        : 'Notifies you immediately when OpenAI, Claude, or Google Gemini degrades or recovers.'
                    }
                    checked={notifState.service_outage}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('service_outage')}
                  />
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={
                      ko
                        ? '🎁 리셋권(Banked Reset) 만료 임박 · 신규 지급'
                        : '🎁 Banked Reset expiring (<24h) & new grants'
                    }
                    description={
                      ko
                        ? '새 리셋권이 지급되거나 보유한 리셋권이 24시간 안에 소멸되기 전에 알림을 보냅니다.'
                        : 'Alerts when a new Banked Reset credit is granted or before one expires within 24 hours.'
                    }
                    checked={notifState.banked_expiry_24h}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('banked_expiry_24h')}
                  />
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={ko ? '월간 API 크레딧 소멸 D-3' : 'Monthly API credit expiry (D-3)'}
                    description={
                      ko
                        ? 'OpenAI Pro와 Claude Max/Ultra의 월간 API 크레딧은 이월되지 않습니다. 소멸 3일 전에 알려드립니다.'
                        : 'Get a reminder 3 days before unused monthly API credits expire on OpenAI Pro and Claude Max/Ultra. Credits do not roll over.'}
                    checked={notifState.perk_credit_expiry ?? true}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('perk_credit_expiry')}
                  />
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={ko ? '구독 재결제 D-3 리마인더' : 'Subscription renewal D-3 reminder'}
                    description={
                      ko
                        ? '월간 구독 갱신일 3일 전에 남은 쿼터를 미리 소진하도록 알려줍니다.'
                        : 'Reminds you 3 days before billing renewal so unused capacity is not wasted.'
                    }
                    checked={notifState.renewal_d3}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('renewal_d3')}
                  />
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={
                      ko
                        ? '한도 소진(≤5%) 리셋 카운트다운'
                        : 'Depleted (≤5%) reset countdown'
                    }
                    description={
                      ko
                        ? '세션·주간 한도가 바닥나서 기다릴 때만 선택한 간격으로 예고 및 복구 완료 알림을 보냅니다.'
                        : 'When a window hits ≤5% and you are waiting, sends countdown alerts at your chosen intervals plus completion.'
                    }
                    checked={notifState.reset_countdown_enabled}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('reset_countdown_enabled')}
                  />
                  {notifState.reset_countdown_enabled && (
                    <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
                      {(
                        [
                          { min: 60, label: ko ? '1시간 전' : '1h' },
                          { min: 30, label: ko ? '30분 전' : '30m' },
                          { min: 15, label: ko ? '15분 전' : '15m' },
                          { min: 5, label: ko ? '5분 전' : '5m' },
                          { min: 1, label: ko ? '1분 전' : '1m' },
                          { min: 0, label: ko ? '완료' : 'Done' },
                        ] as const
                      ).map((step) => {
                        const active = notifState.reset_countdown_minutes.includes(step.min);
                        return (
                          <button
                            key={step.min}
                            type="button"
                            disabled={savingNotif || !notifState.enabled}
                            onClick={() => handleToggleCountdownMilestone(step.min)}
                            className="rounded-md px-2 py-1 text-[11px] font-semibold transition cursor-pointer disabled:opacity-50"
                            style={
                              active
                                ? {
                                    backgroundColor: 'var(--btn-primary-bg)',
                                    color: 'var(--btn-primary-ink)',
                                  }
                                : {
                                    backgroundColor: 'var(--surface)',
                                    border: '1px solid var(--border)',
                                    color: 'var(--ink-secondary)',
                                  }
                            }
                          >
                            {step.label}
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={
                      ko
                        ? '여유 잔여(20~99%) 증발 방지 알림'
                        : 'Unused quota (20–99%) evaporation alert'
                    }
                    description={
                      ko
                        ? '아직 여유가 남아 있을 때는 5h 세션 1시간 전, 주간 한도 24시간·6시간 전에만 조용히 소진 알림을 보냅니다. (미사용 100% 생략)'
                        : 'When quota still remains, gently reminds you 1h before a 5h reset and 24h / 6h before a weekly reset (skips idle 100%).'
                    }
                    checked={notifState.unused_quota_warning}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('unused_quota_warning')}
                  />
                </div>

                <div className="border-t pt-3" style={{ borderColor: 'var(--border)' }}>
                  <ToggleRow
                    title={ko ? '5시간 세션 한도 복구 알림' : '5-hour session window recovery'}
                    description={
                      ko
                        ? '소진됐던 5시간 세션 쿼터가 다시 열리면 바로 알려드립니다.'
                        : 'Notifies you as soon as a depleted 5h rolling session recovers.'
                    }
                    checked={notifState.session_recovery}
                    disabled={savingNotif || !notifState.enabled}
                    onChange={() => handleNotifFieldToggle('session_recovery')}
                  />
                </div>
              </div>

              {/* Telegram Mobile Push & Remote Control (1-Click Auto-Pairing) */}
              <div
                className="rounded-xl border p-4"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="flex items-start gap-3">
                    <div
                      className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                      style={{
                        backgroundColor: 'var(--surface)',
                        border: '1px solid var(--border)',
                      }}
                    >
                      <Send className="h-3.5 w-3.5" />
                    </div>
                    <div>
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-xs font-bold">
                          {ko ? '📱 텔레그램 모바일 알림 · 원격 제어' : '📱 Telegram Mobile Alerts & Remote Bot'}
                        </span>
                        <StatusPill
                          ok={Boolean(telegram?.connected)}
                          okLabel={
                            privacy
                              ? ko
                                ? '연결됨'
                                : 'Connected'
                              : telegram?.bot_username
                                ? `@${telegram.bot_username}`
                                : ko
                                  ? '연결됨'
                                  : 'Connected'
                          }
                          todoLabel={
                            telegram?.pairing
                              ? ko
                                ? 'Start 대기 중...'
                                : 'Waiting for Start...'
                              : ko
                                ? '미연결'
                                : 'Not connected'
                          }
                        />
                      </div>
                      <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--ink-secondary)' }}>
                        {ko
                          ? '외출 중에도 아이폰으로 글로벌 리셋 예고·작업 완료 알림을 받고, 텔레그램에서 /cook · /start5h · /switch 로 원격 제어합니다. (100% 아웃바운드 폴링 · 포트 개방 불필요)'
                          : 'Receive push alerts on your phone and run /cook, /start5h, /switch, /sessions remotely via your own private Telegram bot (zero open ports).'}
                      </p>
                    </div>
                  </div>
                  {telegram?.connected && (
                    <ToggleSwitch
                      checked={telegram.enabled}
                      disabled={tgBusy}
                      onChange={() => handleUpdateTelegramPatch({ enabled: !telegram.enabled })}
                      ariaLabel={ko ? '텔레그램 사용' : 'Enable Telegram'}
                    />
                  )}
                </div>

                {/* Connected View */}
                {telegram?.connected ? (
                  <div
                    className="mt-3.5 space-y-3 border-t pt-3"
                    style={{ borderColor: 'var(--border)' }}
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                      <span style={{ color: 'var(--ink-secondary)' }}>
                        {ko ? '연결된 채팅: ' : 'Paired chat: '}
                        <strong style={{ color: 'var(--ink)' }}>
                          {privacy ? 'Paired Chat' : (telegram.chat_label ?? 'Paired')} ({telegram.chat_id_masked})
                        </strong>
                      </span>
                      {telegram.deep_link && (
                        <a
                          href={telegram.deep_link}
                          target="_blank"
                          rel="noreferrer"
                          className="inline-flex items-center gap-1 font-semibold hover:underline"
                          style={{ color: 'var(--ink)' }}
                        >
                          {ko ? '텔레그램 봇 열기' : 'Open Bot'}
                          <ExternalLink className="h-3 w-3" />
                        </a>
                      )}
                    </div>

                    <ToggleRow
                      title={ko ? '중요 알림 모바일 미러링' : 'Mirror important alerts to phone'}
                      description={
                        ko
                          ? '글로벌 리셋 예고(KST), 1순위 변경, 5h 타이머, 자동 페일오버, 서비스 장애 알림 전송'
                          : 'Global reset alerts, #1 priority shifts, 5h timers, failover, and service outages.'
                      }
                      checked={telegram.notify_alerts}
                      disabled={tgBusy || !telegram.enabled}
                      onChange={() =>
                        handleUpdateTelegramPatch({ notify_alerts: !telegram.notify_alerts })
                      }
                    />
                    <ToggleRow
                      title={ko ? '에이전트 작업 완료 알림' : 'Agent session finished alerts'}
                      description={
                        ko
                          ? 'Claude · Codex · Antigravity 세션이 응답을 마치면 휴대폰으로 즉시 푸시'
                          : 'Push to Telegram whenever a coding agent session completes.'
                      }
                      checked={telegram.notify_sessions}
                      disabled={tgBusy || !telegram.enabled}
                      onChange={() =>
                        handleUpdateTelegramPatch({ notify_sessions: !telegram.notify_sessions })
                      }
                    />
                    <ToggleRow
                      title={ko ? '원격 명령어 허용 (/cook · /start5h · /switch)' : 'Allow remote commands'}
                      description={
                        ko
                          ? '내 페어링된 chat_id에서 보낸 명령어만 허용하며 타인 메시지는 모두 무시합니다.'
                          : 'Only accepts commands from your paired chat_id; strangers are ignored.'
                      }
                      checked={telegram.allow_remote_commands}
                      disabled={tgBusy || !telegram.enabled}
                      onChange={() =>
                        handleUpdateTelegramPatch({
                          allow_remote_commands: !telegram.allow_remote_commands,
                        })
                      }
                    />

                    {telegram.last_error && (
                      <p className="text-[11px]" style={{ color: 'var(--danger-ink)' }}>
                        {telegram.last_error}
                      </p>
                    )}

                    <div className="flex flex-wrap items-center gap-2 pt-1">
                      <button
                        type="button"
                        disabled={tgBusy}
                        onClick={handleTestTelegram}
                        className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition hover:opacity-80 cursor-pointer disabled:opacity-50"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border-strong)',
                          color: 'var(--ink)',
                        }}
                      >
                        <Send className="h-3 w-3" />
                        {ko ? '테스트 메시지 보내기' : 'Send Test Message'}
                      </button>
                      <button
                        type="button"
                        disabled={tgBusy}
                        onClick={handleDisconnectTelegram}
                        className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer disabled:opacity-50"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border)',
                          color: 'var(--danger-ink)',
                        }}
                      >
                        <Trash2 className="h-3 w-3" />
                        {ko ? '연결 해제' : 'Disconnect'}
                      </button>
                    </div>
                  </div>
                ) : (
                  /* 2-Step "딸깍" Auto-Pairing Setup Wizard */
                  <div
                    className="mt-3.5 space-y-3 border-t pt-3"
                    style={{ borderColor: 'var(--border)' }}
                  >
                    {/* Step 1: Open @BotFather */}
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                        <strong style={{ color: 'var(--ink)' }}>
                          {ko ? '1단계.' : 'Step 1.'}
                        </strong>{' '}
                        {ko
                          ? '@BotFather에서 /newbot → 이름 입력 → 토큰 복사'
                          : 'In @BotFather, send /newbot → pick a name → copy token'}
                      </div>
                      <a
                        href="https://t.me/BotFather?start=newbot"
                        target="_blank"
                        rel="noreferrer"
                        className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-semibold transition hover:opacity-80"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border-strong)',
                          color: 'var(--ink)',
                        }}
                      >
                        <ExternalLink className="h-3 w-3" />
                        {ko ? '@BotFather 열기 (1클릭)' : 'Open @BotFather'}
                      </a>
                    </div>

                    {/* Step 2: Paste token -> Auto-Pairing */}
                    <div className="space-y-1.5">
                      <div className="text-[11px]" style={{ color: 'var(--ink-secondary)' }}>
                        <strong style={{ color: 'var(--ink)' }}>
                          {ko ? '2단계.' : 'Step 2.'}
                        </strong>{' '}
                        {ko
                          ? '토큰만 붙여넣고 버튼 클릭 (chat_id는 Start 누르면 자동 감지!)'
                          : 'Paste your bot token below — chat_id is auto-detected when you tap Start!'}
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <input
                          type="password"
                          value={tgTokenInput}
                          onChange={(e) => {
                            setTgTokenInput(e.target.value);
                            if (tgError) setTgError(null);
                          }}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' && !e.nativeEvent.isComposing && !tgBusy) {
                              handlePairTelegram();
                            }
                          }}
                          placeholder="123456789:ABCdefGHIjklMNOpqr..."
                          className="min-w-0 flex-1 rounded-lg border px-2.5 py-1.5 font-mono-num text-xs"
                          style={{
                            backgroundColor: 'var(--surface)',
                            borderColor: 'var(--border-strong)',
                            color: 'var(--ink)',
                          }}
                        />
                        <button
                          type="button"
                          disabled={tgBusy || !tgTokenInput.trim()}
                          onClick={handlePairTelegram}
                          className="inline-flex shrink-0 items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer disabled:opacity-45"
                          style={{
                            backgroundColor: 'var(--btn-primary-bg)',
                            color: 'var(--btn-primary-ink)',
                          }}
                        >
                          <Send className="h-3 w-3" />
                          {tgBusy
                            ? ko
                              ? '확인 중...'
                              : 'Verifying...'
                            : ko
                              ? '연결 & 자동 페어링'
                              : 'Connect & Pair'}
                        </button>
                      </div>
                    </div>

                    {/* Step 3: Live Waiting for 1-Tap [Start] */}
                    {telegram?.pairing && telegram.deep_link && (
                      <div
                        className="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2.5"
                        style={{
                          backgroundColor: 'var(--ok-bg)',
                          borderColor: 'var(--border-strong)',
                        }}
                      >
                        <div className="text-[11px]" style={{ color: 'var(--ok-ink)' }}>
                          <strong>@{telegram.bot_username}</strong>{' '}
                          {ko
                            ? '확인 완료! 아래 버튼을 눌러 텔레그램에서 [Start]만 탭하면 자동 완료됩니다.'
                            : 'verified! Tap [Start] in Telegram to finish automatically.'}
                        </div>
                        <a
                          href={telegram.deep_link}
                          target="_blank"
                          rel="noreferrer"
                          className="inline-flex shrink-0 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-bold transition hover:opacity-90"
                          style={{
                            backgroundColor: 'var(--btn-primary-bg)',
                            color: 'var(--btn-primary-ink)',
                          }}
                        >
                          <ExternalLink className="h-3 w-3" />
                          {ko ? '텔레그램에서 [Start] 누르기' : 'Tap [Start] in Telegram'}
                        </a>
                      </div>
                    )}

                    {(tgError || telegram?.last_error) && (
                      <p className="text-[11px]" style={{ color: 'var(--danger-ink)' }}>
                        {tgError || telegram?.last_error}
                      </p>
                    )}

                    {/* AI Agent 1-Click Setup Helper */}
                    <div className="flex items-center justify-between gap-2 pt-0.5">
                      <span className="text-[10.5px]" style={{ color: 'var(--ink-muted)' }}>
                        {ko
                          ? '직접 하기 귀찮다면 AI(Claude·Codex·Antigravity)에게 연결을 맡길 수도 있습니다.'
                          : 'Or let any AI agent configure it via /api/telegram/pair.'}
                      </span>
                      <button
                        type="button"
                        onClick={handleCopyAiTelegramPrompt}
                        className="inline-flex shrink-0 items-center gap-1 rounded-md border px-2 py-1 text-[10.5px] font-medium transition hover:opacity-80 cursor-pointer"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border)',
                          color: 'var(--ink-secondary)',
                        }}
                      >
                        <Copy className="h-2.5 w-2.5" />
                        {ko ? 'AI 연결 프롬프트 복사' : 'Copy AI Setup Prompt'}
                      </button>
                    </div>
                  </div>
                )}
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={handleTestAlert}
                  className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition hover:opacity-80 cursor-pointer"
                  style={{
                    backgroundColor: 'var(--surface)',
                    borderColor: 'var(--border-strong)',
                    color: 'var(--ink)',
                  }}
                >
                  <Bell className="h-3.5 w-3.5" />
                  {ko ? '테스트 알림 보내기' : 'Send Test Alert'}
                </button>
                {status?.is_macos && (
                  <button
                    type="button"
                    onClick={() => handleOpenSettings('notifications')}
                    className="inline-flex items-center gap-1 rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                    style={{
                      backgroundColor: 'var(--surface)',
                      borderColor: 'var(--border)',
                      color: 'var(--ink-secondary)',
                    }}
                  >
                    <ExternalLink className="h-3 w-3" />
                    {ko ? 'macOS 알림 설정 열기' : 'Open macOS Notification Settings'}
                  </button>
                )}
              </div>
            </>
          )}

          {/* TAB 3: Accounts, CLI & Permissions */}
          {activeTab === 'setup' && (
            <>
              {/* Connected Accounts + Keychain Guidance */}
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
                        {ko ? 'AI 계정 연결 & 키체인 허용' : 'AI Accounts & Keychain'}
                      </span>
                      <StatusPill
                        ok={(status?.accounts_count ?? 0) > 0}
                        okLabel={
                          ko
                            ? `${status?.accounts_count ?? 0}개 연결됨`
                            : `${status?.accounts_count ?? 0} connected`
                        }
                        todoLabel={ko ? '계정 없음' : 'Not connected'}
                      />
                    </div>
                    <p
                      className="mt-1 text-[11.5px] leading-relaxed"
                      style={{ color: 'var(--ink-secondary)' }}
                    >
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

              {/* In-Chat CLI + Agent Skill */}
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
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-xs font-bold">
                        {ko ? '채팅 안 바로 실행 (nocap CLI + Skill)' : 'In-Chat CLI & Agent Skill'}
                      </span>
                      <StatusPill
                        ok={Boolean(
                          status?.cli_installed && (status?.skills_installed.length ?? 0) > 0,
                        )}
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
                    <p
                      className="mt-1 text-[11.5px] leading-relaxed"
                      style={{ color: 'var(--ink-secondary)' }}
                    >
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
                        <span
                          className="font-mono-num text-[10px]"
                          style={{ color: 'var(--ink-muted)' }}
                        >
                          {status.cli_path}
                        </span>
                      )}
                    </div>
                  </div>
                </div>
              </div>

              {/* Thread Handoff & Accessibility (Optional) */}
              <div
                className="rounded-xl border p-4"
                style={{ borderColor: 'var(--border)', backgroundColor: 'var(--surface-subtle)' }}
              >
                <div className="flex items-start gap-3">
                  <div
                    className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg"
                    style={{ backgroundColor: 'var(--surface)', border: '1px solid var(--border)' }}
                  >
                    <Keyboard className="h-4 w-4" />
                  </div>
                  <div className="flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-xs font-bold">
                        {ko
                          ? '세션 전송 방식 & 손쉬운 사용 권한 (선택)'
                          : 'Thread Handoff & Accessibility (Optional)'}
                      </span>
                      <StatusPill
                        ok={Boolean(status?.accessibility_granted)}
                        okLabel={ko ? '허용됨' : 'Granted'}
                        todoLabel={ko ? '선택 사항' : 'Optional'}
                      />
                    </div>
                    <p
                      className="mt-1 text-[11.5px] leading-relaxed"
                      style={{ color: 'var(--ink-secondary)' }}
                    >
                      {ko
                        ? 'Codex·Claude는 네이티브 CLI와 공식 딥링크로 권한 없이도 정확한 스레드에 바로 이동·전송됩니다. Antigravity는 외부 대화 딥링크 미지원으로 다른 대화 오염을 막기 위해 안전 복사(클립보드 복사 후 직접 ⌘V)로 동작합니다.'
                        : 'Codex & Claude resume and jump to exact threads directly via native CLI & official deep links (no Accessibility needed). Antigravity uses Safe Copy mode (clipboard + app focus) so it never pastes into the wrong chat.'}
                    </p>
                    <div className="mt-3 flex flex-wrap items-center gap-2">
                      <button
                        type="button"
                        onClick={() => handleOpenSettings('accessibility')}
                        className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border-strong)',
                          color: 'var(--ink)',
                        }}
                      >
                        <ExternalLink className="h-3 w-3" />
                        {ko ? '손쉬운 사용 열기' : 'Open Accessibility'}
                      </button>
                      <button
                        type="button"
                        onClick={checkStatus}
                        className="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
                        style={{
                          backgroundColor: 'var(--surface)',
                          borderColor: 'var(--border)',
                          color: 'var(--ink-secondary)',
                        }}
                      >
                        <RefreshCw className={`h-3 w-3 ${checking ? 'animate-spin' : ''}`} />
                        {ko ? '다시 확인' : 'Re-check'}
                      </button>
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
            </>
          )}
        </div>

        {/* Footer */}
        <div
          className="flex items-center justify-between px-6 py-3.5"
          style={{ borderTop: '1px solid var(--border)' }}
        >
          <div className="flex items-center gap-3">
            <button
              type="button"
              onClick={checkStatus}
              className="inline-flex items-center gap-1.5 text-xs font-medium transition hover:opacity-80 cursor-pointer"
              style={{ color: 'var(--ink-secondary)' }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${checking ? 'animate-spin' : ''}`} />
              {ko ? '상태 새로고침' : 'Refresh Status'}
            </button>
            <span
              className="hidden font-mono-num text-[10px] sm:inline"
              style={{ color: 'var(--ink-muted)' }}
            >
              ⌘,
            </span>
          </div>

          <button
            type="button"
            onClick={onClose}
            className="rounded-lg px-4 py-1.5 text-xs font-semibold transition hover:opacity-90 cursor-pointer"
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

function ToggleSwitch({
  checked,
  disabled,
  onChange,
  ariaLabel,
}: {
  checked: boolean;
  disabled?: boolean;
  onChange: () => void;
  ariaLabel: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      disabled={disabled}
      onClick={onChange}
      className="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors cursor-pointer disabled:opacity-45"
      style={{
        backgroundColor: checked ? 'var(--btn-primary-bg)' : 'var(--border-strong)',
      }}
    >
      <span
        className={`inline-block h-3.5 w-3.5 transform rounded-full transition-transform ${
          checked ? 'translate-x-4.5' : 'translate-x-1'
        }`}
        style={{ backgroundColor: checked ? 'var(--btn-primary-ink)' : 'var(--surface)' }}
      />
    </button>
  );
}

function ToggleRow({
  icon: Icon,
  title,
  description,
  checked,
  disabled,
  onChange,
}: {
  icon?: typeof Eye;
  title: string;
  description: string;
  checked: boolean;
  disabled?: boolean;
  onChange: () => void;
}) {
  return (
    <div className="flex items-center justify-between gap-4">
      <div className="min-w-0">
        <div className="flex items-center gap-1.5 text-xs font-medium">
          {Icon && <Icon className="h-3.5 w-3.5 shrink-0" style={{ color: 'var(--ink-muted)' }} />}
          <span>{title}</span>
        </div>
        <p className="mt-0.5 text-[11px] leading-snug" style={{ color: 'var(--ink-secondary)' }}>
          {description}
        </p>
      </div>
      <ToggleSwitch checked={checked} disabled={disabled} onChange={onChange} ariaLabel={title} />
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
      {ok && <CheckCircle2 className="h-2.5 w-2.5" />}
      {ok ? okLabel : todoLabel}
    </span>
  );
}
