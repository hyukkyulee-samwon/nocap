import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import { mergeVoiceTranscript } from './voiceText';

interface Recognizer { lang: string; interimResults: boolean; continuous: boolean; onstart: (() => void) | null; onresult: ((e: { results: SpeechRecognitionResultList }) => void) | null; onerror: ((e: { error: string }) => void) | null; onend: (() => void) | null; start(): void; stop(): void; abort(): void; }
type NativeEvent = { type: 'listening' | 'cancelled'; requestId: string } | { type: 'level'; requestId: string; level: number } | { type: 'result'; requestId: string; text: string; isFinal: boolean } | { type: 'end'; requestId: string; text: string; autoSend?: boolean } | { type: 'error'; requestId: string; code: string };
type SpeechWindow = Window & { SpeechRecognition?: new () => Recognizer; webkitSpeechRecognition?: new () => Recognizer; __NOCAP_NATIVE_VOICE__?: boolean; webkit?: { messageHandlers?: { nocapVoice?: { postMessage(msg: Record<string, unknown>): void } } }; __nocapVoiceEvent?: (event: NativeEvent) => void; };
interface VoiceOptions { ko: boolean; onLiveDraft: (draft: string) => void; onError: (message: string) => void; }
interface Dictation { requestId: string; text: string; recognizer?: Recognizer; stopMeter?: () => void; stopDeadline?: number; }

const PERM_ERR: [string, string] = ['Allow microphone and speech recognition access to dictate.', '음성 입력을 사용하려면 마이크와 음성 인식 권한을 허용해 주세요.'];
const ERRORS: Record<string, [string, string]> = {
  'not-allowed': PERM_ERR, 'service-not-allowed': PERM_ERR,
  'dictation-disabled': ['Enable Dictation in macOS System Settings > Keyboard.', 'macOS 시스템 설정 > 키보드 > 받아쓰기를 켜 주세요.'],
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

export function useVoice(options: VoiceOptions) {
  const browser: SpeechWindow | undefined = typeof window === 'undefined' ? undefined : window;
  const native = useMemo(() => (browser?.__NOCAP_NATIVE_VOICE__ === true ? browser.webkit?.messageHandlers?.nocapVoice : undefined), [browser]);
  const Recognition = browser?.SpeechRecognition ?? browser?.webkitSpeechRecognition;
  const sttSupported = !!native || !!Recognition;
  const cur = useRef(options); useLayoutEffect(() => { cur.current = options; });
  const active = useRef<Dictation | null>(null), baseDraft = useRef(''), levelRef = useRef(0);
  const [phase, setPhase] = useState<'idle' | 'starting' | 'listening'>('idle');
  const ctrl = useMemo(() => {
    const reportErr = (code: string) => cur.current.onError((ERRORS[code] ?? FALLBACK_ERR)[cur.current.ko ? 1 : 0]);
    const clear = () => {
      const s = active.current; if (!s) return;
      active.current = null; clearTimeout(s.stopDeadline); s.stopMeter?.();
      if (s.recognizer) { s.recognizer.onstart = s.recognizer.onresult = s.recognizer.onerror = s.recognizer.onend = null; try { s.recognizer.abort(); } catch {} }
      levelRef.current = 0; setPhase('idle');
    };
    const publish = (s: Dictation, text: string) => { s.text = text; cur.current.onLiveDraft(mergeVoiceTranscript(baseDraft.current, text)); };
    const end = (s: Dictation) => { if (active.current !== s) return; clear(); };
    const fail = (code: string) => { clear(); if (code !== 'aborted') reportErr(code); };
    const finishListening = () => {
      const s = active.current; if (!s) return;
      if (native) { native.postMessage({ action: 'stop', requestId: s.requestId, autoSend: false }); return; }
      if (s.stopDeadline !== undefined) return;
      s.stopMeter?.(); s.stopDeadline = window.setTimeout(() => end(s), 260);
      try { s.recognizer?.stop(); } catch { end(s); }
    };
    const commitForImmediateSend = (): string | null => {
      const s = active.current; if (!s) return null;
      const merged = s.text ? mergeVoiceTranscript(baseDraft.current, s.text) : baseDraft.current;
      clear(); native?.postMessage({ action: 'cancel', requestId: s.requestId }); return merged;
    };
    const cancelListening = () => { if (active.current) { commitForImmediateSend(); cur.current.onLiveDraft(baseDraft.current); } };
    const startListening = (draft: string) => {
      if (active.current || (!native && !Recognition)) return;
      baseDraft.current = draft;
      const lang = cur.current.ko ? 'ko-KR' : 'en-US', s: Dictation = { requestId: native ? crypto.randomUUID() : '', text: '' };
      active.current = s; setPhase('starting');
      try {
        if (native) { native.postMessage({ action: 'start', requestId: s.requestId, lang, autoSendOnSilence: false }); return; }
        if (!Recognition) return;
        const rec = new Recognition(); s.recognizer = rec; rec.lang = lang; rec.interimResults = rec.continuous = true;
        rec.onstart = () => { if (active.current === s && s.stopDeadline === undefined) { setPhase('listening'); s.stopMeter = browserMeter(v => { if (active.current === s) levelRef.current = v; }); } };
        rec.onresult = ev => { if (active.current !== s) return; const text = Array.from(ev.results, r => r[0]?.transcript.trim()).filter(Boolean).join(' '); publish(s, text); };
        rec.onend = () => end(s);
        rec.onerror = ev => { if (active.current === s) { if (s.stopDeadline !== undefined || s.text.trim()) end(s); else fail(ev.error); } };
        rec.start();
      } catch { fail('audio-capture'); }
    };
    const receive = (ev: NativeEvent) => {
      const s = active.current; if (!s || s.requestId !== ev.requestId) return;
      if (ev.type === 'listening') setPhase('listening'); else if (ev.type === 'level') levelRef.current = ev.level;
      else if (ev.type === 'result') publish(s, ev.text); else if (ev.type === 'end') { if (s.text !== ev.text) publish(s, ev.text); end(s); }
      else if (ev.type === 'cancelled') clear(); else if (ev.type === 'error') fail(ev.code);
    };
    return { startListening, finishListening, cancelListening, commitForImmediateSend, receive };
  }, [native, Recognition]);
  useLayoutEffect(() => { if (!browser || !native) return; browser.__nocapVoiceEvent = ctrl.receive; return () => { if (browser.__nocapVoiceEvent === ctrl.receive) delete browser.__nocapVoiceEvent; }; }, [browser, native, ctrl]);
  useLayoutEffect(() => () => { ctrl.commitForImmediateSend(); }, [ctrl]);
  return useMemo(() => ({
    sttSupported, listening: phase !== 'idle', starting: phase === 'starting', get level() { return levelRef.current; },
    startListening: ctrl.startListening, finishListening: ctrl.finishListening, cancelListening: ctrl.cancelListening, commitForImmediateSend: ctrl.commitForImmediateSend,
  }), [sttSupported, phase, ctrl]);
}
