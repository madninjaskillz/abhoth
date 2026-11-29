#!/usr/bin/env python3
"""Adds Abhoth's Android parts (D160) to the project `tauri android init` generated:
notifications, and the phone layout's native side (microphone, share and save, system bars).

Usage: patch.py <gen/android dir> <google-services.json>

- the Kotlin in mobile/android/kotlin (FCM service, notification actions, the webview bridge)
  goes next to the generated MainActivity, which gains a call at start (AbhothPush.start) and
  one when its webview exists (AbhothBridge.attach);
- the manifest gains the notification and microphone permissions, the FCM service, the action
  receiver and the file provider that shares the Media screen's files;
- Gradle gains the google-services plugin and firebase-messaging;
- google-services.json goes into app/ (CI passes the real one from a secret, or a placeholder
  that builds but never receives: notifications then stay off).

Every edit checks the text it expects is there, so a changed template fails loudly.
"""

import pathlib
import shutil
import sys

GOOGLE_SERVICES_PLUGIN = "4.4.2"
FIREBASE_MESSAGING = "24.1.0"
PACKAGE = "app.abhoth.mobile"


def edit(path: pathlib.Path, old: str, new: str, *, once=True):
    text = path.read_text(encoding="utf-8")
    if new in text:
        return
    if old not in text:
        sys.exit(f"patch.py: {path}: expected {old!r}")
    path.write_text(text.replace(old, new, 1 if once else -1), encoding="utf-8")


def main():
    gen = pathlib.Path(sys.argv[1])
    services = pathlib.Path(sys.argv[2])
    here = pathlib.Path(__file__).resolve().parent
    app = gen / "app"
    src = app / "src" / "main"
    pkg = src / "java" / pathlib.Path(*PACKAGE.split("."))
    if not (pkg / "MainActivity.kt").exists():
        sys.exit(f"patch.py: no {pkg / 'MainActivity.kt'}")

    for k in sorted((here / "kotlin").glob("*.kt")):
        shutil.copy(k, pkg / k.name)

    main_activity = pkg / "MainActivity.kt"
    text = main_activity.read_text(encoding="utf-8")
    if "AbhothPush.start" not in text:
        if "super.onCreate(savedInstanceState)" in text:
            text = text.replace(
                "super.onCreate(savedInstanceState)",
                "super.onCreate(savedInstanceState)\n    AbhothPush.start(this)",
                1,
            )
        else:
            body = "class MainActivity : TauriActivity()"
            if body not in text:
                sys.exit("patch.py: MainActivity is not the expected TauriActivity")
            text = text.replace(body + " {\n}", body)
            text = text.replace(
                body,
                body
                + " {\n  override fun onCreate(savedInstanceState: android.os.Bundle?) {\n"
                + "    super.onCreate(savedInstanceState)\n    AbhothPush.start(this)\n  }\n}",
                1,
            )
        main_activity.write_text(text, encoding="utf-8")
    text = main_activity.read_text(encoding="utf-8")
    if "AbhothBridge.attach" not in text:
        end = text.rstrip().rfind("}")
        if end < 0:
            sys.exit("patch.py: MainActivity has no class body")
        text = (
            text[:end].rstrip()
            + "\n\n  override fun onWebViewCreate(webView: android.webkit.WebView) {\n"
            + "    super.onWebViewCreate(webView)\n    AbhothBridge.attach(this, webView)\n  }\n}\n"
        )
        main_activity.write_text(text, encoding="utf-8")

    manifest = src / "AndroidManifest.xml"
    edit(
        manifest,
        "<application",
        '<uses-permission android:name="android.permission.POST_NOTIFICATIONS" />\n'
        '    <uses-permission android:name="android.permission.RECORD_AUDIO" />\n'
        '    <uses-permission android:name="android.permission.MODIFY_AUDIO_SETTINGS" />\n'
        "    <application",
    )
    edit(
        manifest,
        "</application>",
        """    <service android:name=".AbhothMessagingService" android:exported="false">
            <intent-filter>
                <action android:name="com.google.firebase.MESSAGING_EVENT" />
            </intent-filter>
        </service>
        <receiver android:name=".AbhothActionReceiver" android:exported="false" />
        <provider
            android:name=".AbhothFileProvider"
            android:authorities="${applicationId}.abhoth.files"
            android:exported="false"
            android:grantUriPermissions="true">
            <meta-data
                android:name="android.support.FILE_PROVIDER_PATHS"
                android:resource="@xml/abhoth_files" />
        </provider>
    </application>""",
    )

    xml = src / "res" / "xml"
    xml.mkdir(parents=True, exist_ok=True)
    (xml / "abhoth_files.xml").write_text(
        '<?xml version="1.0" encoding="utf-8"?>\n<paths>\n    <files-path name="media" path="media/" />\n</paths>\n',
        encoding="utf-8",
    )

    root = gen / "build.gradle.kts"
    edit(
        root,
        'classpath("com.android.tools.build:gradle:',
        f'classpath("com.google.gms:google-services:{GOOGLE_SERVICES_PLUGIN}")\n        classpath("com.android.tools.build:gradle:',
    )
    build = app / "build.gradle.kts"
    edit(build, "plugins {", 'plugins {\n    id("com.google.gms.google-services")')
    edit(
        build,
        "dependencies {",
        f'dependencies {{\n    implementation("com.google.firebase:firebase-messaging:{FIREBASE_MESSAGING}")',
    )
    shutil.copy(services, app / "google-services.json")
    print("patch.py: notifications and the phone layout's native side added (", services.name, ")")


if __name__ == "__main__":
    main()
