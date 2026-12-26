# Preserve JNA reflection and UniFFI generated bindings for release builds
-keepclassmembers class * extends com.sun.jna.Structure { *; }
-keep class com.sun.jna.** { *; }
-dontwarn com.sun.jna.**
-keep class uniffi.** { *; }
