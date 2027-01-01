#include "KoASR.h"
#include <transcribe.h>
#include <cstring>

void *nocap_asr_open(const char *modelPath) {
    if (!modelPath || !*modelPath) return nullptr;
    // transcribe.cpp requires one process-wide log policy before first use.
    static const bool quiet = (transcribe_log_set(nullptr, nullptr), true);
    (void)quiet;
    transcribe_session *session = nullptr;
    // Default backend selection tries Metal and falls back to the CPU.
    if (transcribe_open(modelPath, nullptr, nullptr, &session) != TRANSCRIBE_OK) return nullptr;
    return session;
}

int nocap_asr_decode(void *handle, const float *samples, int count, char *out, int capacity) {
    if (!out || capacity < 1) return -1;
    out[0] = '\0';
    if (!handle || !samples || count <= 0) return -1;
    auto *session = static_cast<transcribe_session *>(handle);
    transcribe_run_params params;
    transcribe_run_params_init(&params);
    params.language = "ko";
    params.transcript_style = TRANSCRIBE_TRANSCRIPT_STYLE_CLEAN;
    params.timestamps = TRANSCRIBE_TIMESTAMPS_NONE;
    if (transcribe_run(session, samples, count, &params) != TRANSCRIBE_OK) return -2;
    const char *text = transcribe_full_text(session);
    if (!text) return -2;
    const size_t length = std::strlen(text);
    if (length >= static_cast<size_t>(capacity)) return -3;
    std::memcpy(out, text, length + 1);
    return 0;
}

void nocap_asr_close(void *handle) {
    if (handle) transcribe_close(static_cast<transcribe_session *>(handle));
}
