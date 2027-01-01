import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { mergeVoiceTranscript } from './voiceText';

interface Recognizer { lang: string; interimResults: boolean; continuous: boolean; onstart: (() => void) | null; onresult: ((e: { results: SpeechRecognitionResultList }) => void) | null; onerror: ((e: { error: string }) => void) | null; onend: (() => void) | null; start(): void; stop(): void; abort(): void; }
type NativeEvent = { type: 'listening'; requestId: string; engine?: string } | { type: 'cancelled'; requestId: string } | { type: 'level'; requestId: string; level: number } | { type: 'result'; requestId: string; text: string; isFinal: boolean } | { type: 'end'; requestId: string; text: string; autoSend?: boolean; needsReview?: boolean } | { type: 'error'; requestId: string; code: string };
interface VoiceBridge { postMessage(msg: Record<string, unknown>): void; }
type VoicePhase = 'idle' | 'starting' | 'listening' | 'local' | 'finishing' | 'sendPending';
type SpeechWindow = Window & { SpeechRecognition?: new () => Recognizer; webkitSpeechRecognition?: new () => Recognizer; __NOCAP_NATIVE_VOICE__?: boolean; webkit?: { messageHandlers?: { nocapVoice?: VoiceBridge } }; __nocapVoiceEvent?: (event: NativeEvent) => void; };
interface VoiceOptions { ko: boolean; onLiveDraft: (draft: string) => void; onError: (message: string) => void; }
interface Dictation { requestId: string; text: string; recognizer?: Recognizer; stopMeter?: () => void; stopDeadline?: ReturnType<typeof setTimeout>; local?: boolean; send?: (draft: string) => void; }

const PERM_ERR: [string, string] = ['Allow microphone and speech recognition access to dictate.', '음성 입력을 사용하려면 마이크와 음성 인식 권한을 허용해 주세요.'];
const ERRORS: Record<string, [string, string]> = {
  'not-allowed': PERM_ERR, 'service-not-allowed': PERM_ERR,
  'dictation-disabled': ['Enable Dictation in macOS System Settings > Keyboard.', 'macOS 시스템 설정 > 키보드 > 받아쓰기를 켜 주세요.'],
  'local-recognition-failed': ['Dictation stopped. Your draft is saved. Try again with macOS dictation.', '음성 입력이 중단되어 초안을 남겼습니다. 다시 누르면 Mac 받아쓰기를 사용합니다.'],
  'dictation-interrupted': ['Could not finish dictation. Check your draft and try again.', '음성 입력을 마치지 못했습니다. 초안을 확인하고 다시 시도해 주세요.'],
  'dictation-unconfirmed': ['Speech could not be confirmed. Nothing was sent. Review your draft and send again.', '음성을 확인할 수 없어 전송하지 않았습니다. 초안을 확인하고 다시 보내 주세요.'],
  'audio-capture': ['Could not start the microphone.', '마이크를 시작할 수 없습니다.'],
};
const FALLBACK_ERR: [string, string] = ['Could not recognize speech. Try again.', '음성을 인식할 수 없습니다. 다시 시도해 주세요.'];

function browserMeter(report: (level: number) => void) {
  let closed = false, stream: MediaStream | undefined, ctx: AudioContext | undefined, timer: number | undefined;
  const close = () => { closed = true; clearInterval(timer); stream?.getTracks().forEach(t => t.stop()); stream = undefined; if (ctx) { void ctx.close().catch(() => {}); ctx = undefined; } };
  if (navigator.mediaDevices?.getUserMedia && typeof AudioContext !== 'undefined') {
    void navigator.mediaDevices.getUserMedia({ audio: true }).then(input => {
      stream = input; if (closed) { close(); return; }
      ctx = new AudioContext(); const analyser = ctx.createAnalyser(); analyser.fftSize = 1024;
      ctx.createMediaStreamSource(input).connect(analyser); const samples = new Float32Array(1024); void ctx.resume().catch(close);
      timer = window.setInterval(() => {
        analyser.getFloatTimeDomainData(samples); let energy = 0;
        for (let i = 0; i < samples.length; i++) energy += samples[i] * samples[i];
        report(Math.max(0, Math.min(1, (10 * Math.log10(Math.max(1e-10, energy / samples.length)) + 50) / 50)));
      }, 50);
    }).catch(close);
  }
  return close;
}

export function createVoiceController(native: VoiceBridge | undefined, Recognition: SpeechWindow['SpeechRecognition'],
  options: { current: VoiceOptions }, setPhase: (phase: VoicePhase) => void) {
  let active: Dictation | null = null, baseDraft = '', level = 0;
  const reportErr = (code: string) => options.current.onError((ERRORS[code] ?? FALLBACK_ERR)[options.current.ko ? 1 : 0]);
  const clear = () => {
    const s = active; if (!s) return;
    active = null; clearTimeout(s.stopDeadline); s.stopMeter?.();
    if (s.recognizer) { s.recognizer.onstart = s.recognizer.onresult = s.recognizer.onerror = s.recognizer.onend = null; try { s.recognizer.abort(); } catch {} }
    level = 0; setPhase('idle');
  };
  const publish = (s: Dictation, text: string) => { s.text = text; options.current.onLiveDraft(mergeVoiceTranscript(baseDraft, text)); };
  const end = (s: Dictation) => { if (active !== s) return; clear(); };
  const fail = (code: string) => { clear(); if (code !== 'aborted') reportErr(code); };
  const cancelNative = (s: Dictation) => {
    try { native?.postMessage({ action: 'cancel', requestId: s.requestId }); }
    catch { /* The WebKit bridge may already be detached. */ }
  };
  const finishListening = () => {
    const s = active; if (!s || s.stopDeadline !== undefined) return;
    // Arm the guard before asking the engine to stop. A delayed start or a
    // second click must not restart the meter or issue a second stop.
    const deadline = native ? (s.local ? 6000 : 1200) : 260;
    s.stopDeadline = setTimeout(() => {
      if (active !== s) return;
      if (!native) return end(s);
      // Both native engines normally finish sooner. Never submit a preview
      // if WebKit stops delivering events.
      fail('dictation-interrupted');
      cancelNative(s);
    }, deadline);
    level = 0;
    setPhase(s.send ? 'sendPending' : 'finishing');
    if (native) {
      try { native.postMessage({ action: 'stop', requestId: s.requestId, autoSend: false }); }
      catch { fail('dictation-interrupted'); }
      return;
    }
    s.stopMeter?.();
    try { s.recognizer?.stop(); } catch { end(s); }
  };
  // Only an explicit Send registers a callback. Editing, cancelling, or switching chats
  // clears the session, so even a late native end can no longer submit its words.
  const deferSend = (send: (draft: string) => void) => {
    const s = active; if (!s?.local) return false;
    if (s.send) return true;
    s.send = send;
    // Send can also follow a manual Stop while the decoder is still finishing.
    if (s.stopDeadline !== undefined) setPhase('sendPending');
    else finishListening();
    return true;
  };
  const commitForImmediateSend = (): string | null => {
    const s = active; if (!s) return null;
    const merged = s.text ? mergeVoiceTranscript(baseDraft, s.text) : baseDraft;
    clear(); cancelNative(s); return merged;
  };
  const cancelListening = () => { if (active) { commitForImmediateSend(); options.current.onLiveDraft(baseDraft); } };
  const startListening = (draft: string) => {
    if (active || (!native && !Recognition)) return;
    baseDraft = draft;
    const lang = options.current.ko ? 'ko-KR' : 'en-US', s: Dictation = { requestId: native ? crypto.randomUUID() : '', text: '' };
    active = s; setPhase('starting');
    try {
      if (native) { native.postMessage({ action: 'start', requestId: s.requestId, lang, autoSendOnSilence: false }); return; }
      if (!Recognition) return;
      const rec = new Recognition(); s.recognizer = rec; rec.lang = lang; rec.interimResults = rec.continuous = true;
      rec.onstart = () => {
        if (active !== s || s.stopDeadline !== undefined) return;
        setPhase('listening');
        s.stopMeter = browserMeter(v => { if (active === s && s.stopDeadline === undefined) level = v; });
      };
      rec.onresult = ev => { if (active !== s) return; const text = Array.from(ev.results, r => r[0]?.transcript.trim()).filter(Boolean).join(' '); publish(s, text); };
      rec.onend = () => end(s);
      rec.onerror = ev => { if (active === s) { if (s.stopDeadline !== undefined || s.text.trim()) end(s); else fail(ev.error); } };
      rec.start();
    } catch { fail('audio-capture'); }
  };
  const receive = (ev: NativeEvent) => {
    const s = active; if (!s || s.requestId !== ev.requestId) return;
    if (s.stopDeadline !== undefined && (ev.type === 'listening' || ev.type === 'level')) return;
    if (ev.type === 'listening') {
      s.local = ev.engine === 'koasr';
      setPhase(s.local ? 'local' : 'listening');
    } else if (ev.type === 'level') level = ev.level;
    else if (ev.type === 'result') publish(s, ev.text);
    else if (ev.type === 'end') {
      if (s.local && (ev.needsReview || !ev.text.trim())) {
        // A blank final must not erase a preview or silently send only the prefix.
        if (ev.text.trim() && s.text !== ev.text) publish(s, ev.text);
        end(s);
        if (s.send) reportErr('dictation-unconfirmed');
        return;
      }
      if (s.send) {
        // A send can replace the archive composer immediately. Its draft migration
        // and the approval checks must observe the final words, not the preview.
        flushSync(() => publish(s, ev.text));
        if (active !== s) return;
      } else if (s.text !== ev.text) publish(s, ev.text);
      end(s);
      s.send?.(mergeVoiceTranscript(baseDraft, ev.text));
    } else if (ev.type === 'cancelled') clear(); else if (ev.type === 'error') fail(ev.code);
  };
  return {
    startListening, finishListening, cancelListening, commitForImmediateSend, deferSend, receive,
    get local() { return active?.local === true; }, get level() { return level; },
  };
}

export function useVoice(options: VoiceOptions) {
  const browser: SpeechWindow | undefined = typeof window === 'undefined' ? undefined : window;
  const native = useMemo(() => (browser?.__NOCAP_NATIVE_VOICE__ === true ? browser.webkit?.messageHandlers?.nocapVoice : undefined), [browser]);
  const Recognition = browser?.SpeechRecognition ?? browser?.webkitSpeechRecognition;
  const sttSupported = !!native || !!Recognition;
  const cur = useRef(options); useLayoutEffect(() => { cur.current = options; });
  const [phase, setPhase] = useState<VoicePhase>('idle');
  const ctrl = useMemo(() => createVoiceController(native, Recognition, cur, setPhase), [native, Recognition]);
  useLayoutEffect(() => { if (!browser || !native) return; browser.__nocapVoiceEvent = ctrl.receive; return () => { if (browser.__nocapVoiceEvent === ctrl.receive) delete browser.__nocapVoiceEvent; }; }, [browser, native, ctrl]);
  useLayoutEffect(() => () => { ctrl.commitForImmediateSend(); }, [ctrl]);
  return useMemo(() => ({
    sttSupported, listening: phase !== 'idle', starting: phase === 'starting', nativeStarting: !!native && phase === 'starting', get level() { return ctrl.level; },
    local: ctrl.local, finishing: phase === 'finishing' || phase === 'sendPending', sendPending: phase === 'sendPending', deferSend: ctrl.deferSend,
    startListening: ctrl.startListening, finishListening: ctrl.finishListening, cancelListening: ctrl.cancelListening, commitForImmediateSend: ctrl.commitForImmediateSend,
  }), [sttSupported, phase, ctrl]);
}
