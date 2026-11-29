# OkHttp, coroutines and Play services ship their own consumer rules.
# Manifest components are kept automatically by AAPT-generated rules.

# ML Kit (Google code scanner) finds its components by reflection: registrar class names in the
# manifest, and factories looked up by class. R8 full mode (the AGP default) strips them, so
# GmsBarcodeScanning.getClient() got a null SharedPrefManager and the app crashed when "Scan QR
# code" was tapped. Release builds only; debug isn't minified.
-keep class com.google.mlkit.** { *; }
-keep class com.google.android.gms.internal.mlkit_code_scanner.** { *; }
-keep class com.google.firebase.components.** { *; }
-keep class * implements com.google.firebase.components.ComponentRegistrar { *; }
