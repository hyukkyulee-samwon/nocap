import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { containsHangul, mergeVoiceTranscript, speechChunks, stripMarkdownForSpeech } from './voiceText';

// lib.dom includes the result types but omits the browser-specific recognizer.
interface Recognizer {
  lang: string;
  interimResults: boolean;
  continuous: boolean;
  onstart: (() => void) | null;
  onresult: ((event: { results: SpeechRecognitionResultList }) => void) | null;
  onerror: ((event: { error: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
}

type NativeEvent =
  | { type: 'listening' | 'cancelled'; requestId: string }
  | { type: 'level'; requestId: string; level: number }
  | { type: 'result'; requestId: string; text: string; isFinal: boolean }
  | { type: 'end'; requestId: string; text: string; autoSend: boolean }
  | { type: 'error'; requestId: string; code: string }
  | { type: 'tts_start' | 'tts_end' | 'tts_error'; id: string };

type SpeechWindow = Window & {
  SpeechRecognition?: new () => Recognizer;
  webkitSpeechRecognition?: new () => Recognizer;
  __NOCAP_NATIVE_VOICE__?: boolean;
  webkit?: { messageHandlers?: { nocapVoice?: { postMessage(message: Record<string, unknown>): void } } };
  __nocapVoiceEvent?: (event: NativeEvent) => void;
};

interface VoiceOptions {
  ko: boolean;
  onLiveDraft: (draft: string) => void;
  onFinalAutoSend: (startedTurnId: string | null) => void;
  onError: (message: string) => void;
}

interface Dictation {
  requestId: string;
  text: string;
  autoSend: boolean;
  recognizer?: Recognizer;
  stopMeter?: () => void;
  silenceTimer?: number;
  stopDeadline?: number;
}

const modeKey = 'nocap.voiceMode';

// The meter is optional. A late permission grant must still release its tracks.
function browserMeter(report: (level: number) => void) {
  let closed = false;
  let stream: MediaStream | undefined;
  let context: AudioContext | undefined;
  let timer: number | undefined;
  function close() {
    closed = true;
    window.clearInterval(timer);
    stream?.getTracks().forEach(track => track.stop());
    stream = undefined;
    if (context) void context.close().catch(() => {});
    context = undefined;
  }
  if (navigator.mediaDevices?.getUserMedia && typeof AudioContext !== 'undefined') {
    void navigator.mediaDevices.getUserMedia({ audio: true }).then(input => {
      stream = input;
      if (closed) { close(); return; }
      context = new AudioContext();
      const analyser = context.createAnalyser();
      analyser.fftSize = 1024;
      context.createMediaStreamSource(input).connect(analyser);
      const samples = new Float32Array(analyser.fftSize);
      void context.resume().catch(close);
      timer = window.setInterval(() => {
        analyser.getFloatTimeDomainData(samples);
        let energy = 0;
        for (const sample of samples) energy += sample * sample;
        const db = 10 * Math.log10(Math.max(1e-10, energy / samples.length));
        report(Math.max(0, Math.min(1, (db + 50) / 50)));
      }, 50);
    }).catch(close);
  }
  return close;
}

export function useVoice(options: VoiceOptions) {
  const browser: SpeechWindow | undefined = typeof window === 'undefined' ? undefined : window;
  const native = useMemo(() => browser?.__NOCAP_NATIVE_VOICE__ === true
    ? browser.webkit?.messageHandlers?.nocapVoice : undefined, [browser]);
  const Recognition = browser?.SpeechRecognition ?? browser?.webkitSpeechRecognition;
  const ttsSupported = !!native || (!!browser?.speechSynthesis && typeof SpeechSynthesisUtterance === 'function');
  const [voiceMode, setVoiceMode] = useState(() => {
    try { return localStorage.getItem(modeKey) === 'true'; } catch { return false; }
  });
  useEffect(() => {
    try { localStorage.setItem(modeKey, String(voiceMode)); } catch { /* Storage is optional. */ }
  }, [voiceMode]);
  const current = useRef({ ...options, voiceMode });
  useLayoutEffect(() => { current.current = { ...options, voiceMode }; });

  const active = useRef<Dictation | null>(null);
  const baseDraftRef = useRef('');
  const startedTurnRef = useRef<string | null>(null);
  const level = useRef(0);
  const [phase, setPhase] = useState<'idle' | 'starting' | 'listening'>('idle');
  const speech = useRef<{ id: string; nativeId?: string; utterance?: SpeechSynthesisUtterance } | null>(null);
  const [speakingId, setSpeakingId] = useState<string | null>(null);

  const clearListening = useCallback(() => {
    const session = active.current;
    if (!session) return;
    active.current = null;
    window.clearTimeout(session.silenceTimer);
    window.clearTimeout(session.stopDeadline);
    session.stopMeter?.();
    const rec = session.recognizer;
    if (rec) {
      rec.onstart = rec.onresult = rec.onerror = rec.onend = null;
      try { rec.abort(); } catch { /* Already ended. */ }
    }
    level.current = 0;
    setPhase('idle');
  }, []);

  const commitForImmediateSend = useCallback((): string | null => {
    const session = active.current;
    if (!session) return null;
    const merged = session.text ? mergeVoiceTranscript(baseDraftRef.current, session.text) : baseDraftRef.current;
    clearListening();
    native?.postMessage({ action: 'cancel', requestId: session.requestId });
    return merged;
  }, [clearListening, native]);

  const cancelListening = useCallback(() => {
    if (!active.current) return;
    commitForImmediateSend();
    current.current.onLiveDraft(baseDraftRef.current);
  }, [commitForImmediateSend]);

  const publish = useCallback((session: Dictation, text: string) => {
    session.text = text;
    current.current.onLiveDraft(mergeVoiceTranscript(baseDraftRef.current, text));
  }, []);

  const end = useCallback((session: Dictation, autoSend: boolean) => {
    if (active.current !== session) return;
    clearListening();
    if (autoSend && current.current.voiceMode && session.text.trim()) {
      current.current.onFinalAutoSend(startedTurnRef.current);
    }
  }, [clearListening]);

  const fail = useCallback((code: string) => {
    clearListening();
    if (code === 'aborted') return;
    const { ko, onError } = current.current;
    if (code === 'not-allowed' || code === 'service-not-allowed') {
      onError(ko ? '음성 입력을 사용하려면 마이크와 음성 인식 권한을 허용해 주세요.' : 'Allow microphone and speech recognition access to dictate.');
    } else if (code === 'dictation-disabled') {
      onError(ko ? 'macOS 시스템 설정 > 키보드 > 받아쓰기를 켜 주세요.' : 'Enable Dictation in macOS System Settings > Keyboard.');
    } else if (code === 'audio-capture') {
      onError(ko ? '마이크를 시작할 수 없습니다.' : 'Could not start the microphone.');
    } else {
      onError(ko ? '음성을 인식할 수 없습니다. 다시 시도해 주세요.' : 'Could not recognize speech. Try again.');
    }
  }, [clearListening]);

  const finishListening = useCallback(() => {
    const session = active.current;
    if (!session) return;
    session.autoSend = current.current.voiceMode;
    if (native) {
      native.postMessage({ action: 'stop', requestId: session.requestId, autoSend: session.autoSend });
    } else if (session.stopDeadline === undefined) {
      window.clearTimeout(session.silenceTimer);
      session.stopMeter?.();
      session.stopDeadline = window.setTimeout(() => end(session, session.autoSend), 260);
      try { session.recognizer?.stop(); } catch { end(session, session.autoSend); }
    }
  }, [end, native]);

  const resetBrowserSilence = useCallback((session: Dictation) => {
    window.clearTimeout(session.silenceTimer);
    if (!session.autoSend || !session.text.trim() || session.stopDeadline !== undefined) return;
    session.silenceTimer = window.setTimeout(() => {
      if (active.current === session && current.current.voiceMode) finishListening();
    }, 1400);
  }, [finishListening]);

  useLayoutEffect(() => {
    const session = active.current;
    if (!session || session.autoSend === voiceMode) return;
    session.autoSend = voiceMode;
    if (native) native.postMessage({ action: 'setAutoSendOnSilence', requestId: session.requestId, autoSendOnSilence: voiceMode });
    else resetBrowserSilence(session);
  }, [voiceMode, native, resetBrowserSilence]);

  const stopSpeaking = useCallback(() => {
    const playback = speech.current;
    speech.current = null;
    setSpeakingId(null);
    if (playback?.nativeId) native?.postMessage({ action: 'stopSpeak' });
    if (playback?.utterance) {
      playback.utterance.onend = playback.utterance.onerror = null;
      window.speechSynthesis.cancel();
    }
  }, [native]);

  useLayoutEffect(() => {
    if (!browser || !native) return;
    const receive = (event: NativeEvent) => {
      if ('id' in event) {
        const playback = speech.current;
        if (!playback || event.id !== playback.nativeId) return;
        if (event.type === 'tts_start') { setSpeakingId(playback.id); return; }
        speech.current = null;
        setSpeakingId(null);
        if (event.type === 'tts_error') {
          const { ko, onError } = current.current;
          onError(ko ? '음성 답변을 재생할 수 없습니다.' : 'Could not play the spoken reply.');
        }
        return;
      }
      const session = active.current;
      if (!session || session.requestId !== event.requestId) return;
      switch (event.type) {
        case 'listening': setPhase('listening'); break;
        case 'level': level.current = event.level; break;
        case 'result': publish(session, event.text); break;
        case 'end':
          if (session.text !== event.text) publish(session, event.text);
          end(session, event.autoSend);
          break;
        case 'cancelled': clearListening(); break;
        case 'error': fail(event.code); break;
      }
    };
    browser.__nocapVoiceEvent = receive;
    return () => { if (browser.__nocapVoiceEvent === receive) delete browser.__nocapVoiceEvent; };
  }, [browser, native, end, publish, clearListening, fail]);

  useLayoutEffect(() => () => {
    commitForImmediateSend();
    stopSpeaking();
  }, [commitForImmediateSend, stopSpeaking]);

  function startListening(currentDraft: string, startedTurnId: string | null) {
    if (active.current || (!native && !Recognition)) return;
    stopSpeaking();
    baseDraftRef.current = currentDraft;
    startedTurnRef.current = startedTurnId;
    const lang = current.current.ko ? 'ko-KR' : 'en-US';
    const session: Dictation = {
      requestId: native ? crypto.randomUUID() : '', autoSend: current.current.voiceMode, text: '',
    };
    active.current = session;
    setPhase('starting');
    try {
      if (native) {
        native.postMessage({ action: 'start', requestId: session.requestId, lang, autoSendOnSilence: session.autoSend });
        return;
      }
      if (!Recognition) return;
      const rec = new Recognition();
      session.recognizer = rec;
      rec.lang = lang;
      rec.interimResults = true;
      rec.continuous = true;
      rec.onstart = () => {
        if (active.current !== session || session.stopDeadline !== undefined) return;
        setPhase('listening');
        session.stopMeter = browserMeter(value => { if (active.current === session) level.current = value; });
      };
      rec.onresult = event => {
        if (active.current !== session) return;
        const text = Array.from(event.results, result => result[0]?.transcript.trim()).filter(Boolean).join(' ');
        const changed = text !== session.text;
        publish(session, text);
        if (changed) resetBrowserSilence(session);
      };
      rec.onend = () => end(session, session.autoSend);
      rec.onerror = event => {
        if (active.current !== session) return;
        if (session.stopDeadline !== undefined || session.text.trim()) end(session, session.autoSend);
        else fail(event.error);
      };
      rec.start();
    } catch { fail('audio-capture'); }
  }

  const speak = useCallback((id: string, markdown: string) => {
    if (!ttsSupported || speech.current?.id === id) return;
    const { ko, onError } = current.current;
    const clean = stripMarkdownForSpeech(markdown, ko);
    if (!clean) return;
    const lang = containsHangul(clean) ? 'ko-KR' : 'en-US';
    stopSpeaking();
    commitForImmediateSend();
    const failed = () => onError(ko ? '음성 답변을 재생할 수 없습니다.' : 'Could not play the spoken reply.');
    const playback: NonNullable<typeof speech.current> = { id };
    speech.current = playback;
    setSpeakingId(id);
    if (native) {
      playback.nativeId = crypto.randomUUID();
      native.postMessage({ action: 'speak', id: playback.nativeId, text: clean, lang });
      return;
    }
    const chunks = speechChunks(clean);
    const play = (index: number) => {
      if (speech.current !== playback) return;
      if (index === chunks.length) {
        speech.current = null;
        setSpeakingId(null);
        return;
      }
      try {
        const utterance = new SpeechSynthesisUtterance(chunks[index]);
        utterance.lang = lang;
        utterance.onend = () => {
          if (playback.utterance === utterance) play(index + 1);
        };
        utterance.onerror = event => {
          if (speech.current !== playback || playback.utterance !== utterance) return;
          speech.current = null;
          setSpeakingId(null);
          if (event.error !== 'canceled' && event.error !== 'interrupted') failed();
        };
        playback.utterance = utterance;
        window.speechSynthesis.speak(utterance);
      } catch { stopSpeaking(); failed(); }
    };
    play(0);
  }, [commitForImmediateSend, native, stopSpeaking, ttsSupported]);

  return { sttSupported: !!native || !!Recognition, listening: phase !== 'idle', starting: phase === 'starting',
    get level() { return level.current; }, startListening, finishListening, cancelListening, commitForImmediateSend,
    ttsSupported, voiceMode, setVoiceMode, speakingId, speak, stopSpeaking };
}
