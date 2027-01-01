#include "KoASR.h"

#include <jni.h>
#include <asm/hwcap.h>
#include <sys/auxv.h>
#include <cstring>
#include <string>
#include <vector>

// JNI modified UTF-8 cannot represent every standard UTF-8 path/transcript.
// Move UTF-8 bytes and let the Kotlin boundary convert strings.
extern "C" JNIEXPORT jlong JNICALL
Java_com_nocap_mobile_ui_KoAsrNative_nativeOpen(JNIEnv* env, jobject, jbyteArray path) {
    // Only ggml-cpu is built with these ARMv8.2 extensions. Older devices
    // continue to use the system recognizer without entering its kernels.
    constexpr unsigned long required = HWCAP_ASIMDDP | HWCAP_FPHP | HWCAP_ASIMDHP | HWCAP_ATOMICS;
    if (!path || (getauxval(AT_HWCAP) & required) != required) return 0;
    const jsize size = env->GetArrayLength(path);
    if (size <= 0 || size >= 4096) return 0;
    try {
        std::string file(size, '\0');
        env->GetByteArrayRegion(path, 0, size, reinterpret_cast<jbyte*>(file.data()));
        if (env->ExceptionCheck() || file.find('\0') != std::string::npos) return 0;
        return reinterpret_cast<jlong>(nocap_asr_open(file.c_str()));
    } catch (...) {
        return 0;
    }
}

extern "C" JNIEXPORT jbyteArray JNICALL
Java_com_nocap_mobile_ui_KoAsrNative_nativeDecode(JNIEnv* env, jobject, jlong handle, jfloatArray samples) {
    if (!handle || !samples) return nullptr;
    const jsize count = env->GetArrayLength(samples);
    if (count <= 0 || count > 16000 * 30) return nullptr;
    try {
        // Never pin a Java audio array while the inference worker runs.
        std::vector<float> audio(count);
        env->GetFloatArrayRegion(samples, 0, count, audio.data());
        if (env->ExceptionCheck()) return nullptr;
        char out[8192];
        if (nocap_asr_decode(reinterpret_cast<void*>(handle), audio.data(), count, out, sizeof(out))) return nullptr;
        const jsize length = static_cast<jsize>(std::strlen(out));
        jbyteArray bytes = env->NewByteArray(length);
        if (bytes && length) env->SetByteArrayRegion(bytes, 0, length, reinterpret_cast<const jbyte*>(out));
        return bytes;
    } catch (...) {
        return nullptr;
    }
}

extern "C" JNIEXPORT void JNICALL
Java_com_nocap_mobile_ui_KoAsrNative_nativeClose(JNIEnv*, jobject, jlong handle) {
    nocap_asr_close(reinterpret_cast<void*>(handle));
}
