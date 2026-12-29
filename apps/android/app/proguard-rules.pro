-keep class io.lanremoteapp.android.nativebridge.NativeBridge { *; }
-keep interface io.lanremoteapp.android.nativebridge.NativeBridge$Callbacks { *; }
-keepclassmembers class * implements io.lanremoteapp.android.nativebridge.NativeBridge$Callbacks {
    public void onEvent(java.lang.String);
    public void onVideoFrame(java.lang.String, byte[]);
}
-keep interface io.lanremoteapp.android.nativebridge.NativeBridge$AudioCallbacks { *; }
-keepclassmembers class * implements io.lanremoteapp.android.nativebridge.NativeBridge$AudioCallbacks {
    public void onEvent(java.lang.String);
    public void onAudioFrame(byte[]);
}
