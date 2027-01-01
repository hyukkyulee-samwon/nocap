#pragma once

#ifdef __cplusplus
extern "C" {
#endif

// The caller owns the returned session. Serialize all calls for one session.
void *nocap_asr_open(const char *modelPath);

// 16 kHz mono float PCM. On success, returns 0 and writes a NUL-terminated
// UTF-8 transcript. Never return a truncated or stale result on error.
int nocap_asr_decode(void *handle, const float *samples, int count, char *out, int capacity);
void nocap_asr_close(void *handle);

#ifdef __cplusplus
}
#endif
