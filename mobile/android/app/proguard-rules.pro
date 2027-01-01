-keep class com.nocap.mobile.core.NativeCore { *; }
-keep interface com.nocap.mobile.core.StateCallback { *; }
-keepclassmembers class * implements com.nocap.mobile.core.StateCallback {
    public void onStateChanged(long, long);
}
-keep class com.nocap.mobile.ui.KoAsrNative { *; }
