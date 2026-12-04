// Builds the Tuse Android app: a Trusted Web Activity that opens the Pi's own page full
// screen in Chrome. The page (and so the app) updates with every Pi update; this APK only needs
// rebuilding for a new icon or name. Output in /out: pi-agent.apk and assetlinks.json.
// The signing key is made once and kept in /out: every later version must be signed with it.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { execFileSync } = require('child_process');
const { TwaManifest, TwaGenerator, ConsoleLog, JdkHelper, AndroidSdkTools, Config, GradleWrapper, KeyTool, DigitalAssetLinks } = require('@bubblewrap/core');

const ID = 'net.piagent.app';
(async () => {
  const url = (process.env.APP_URL || '').replace(/\/$/, '');
  if (!url.startsWith('https://')) throw new Error('set APP_URL to the https address of the Pi');
  const out = '/out';
  const log = new ConsoleLog('build');
  const pwFile = path.join(out, 'key-password.txt');
  if (!fs.existsSync(pwFile)) fs.writeFileSync(pwFile, crypto.randomBytes(24).toString('base64url'), { mode: 0o600 });
  const pw = fs.readFileSync(pwFile, 'utf8').trim();
  const keystore = path.join(out, 'pi-agent.keystore');
  const config = new Config(process.env.JAVA_HOME, process.env.ANDROID_HOME);
  const jdk = new JdkHelper(process, config);
  if (!fs.existsSync(keystore)) {
    await new KeyTool(jdk, log).createSigningKey({ path: keystore, alias: 'piagent', password: pw, keypassword: pw,
      fullName: 'Tuse', organizationalUnit: 'Home', organization: 'Tuse', country: 'US' });
  }
  const manifest = await TwaManifest.fromWebManifest(url + '/manifest.webmanifest');
  manifest.packageId = ID;
  manifest.name = 'Tuse';
  manifest.launcherName = 'Tuse';
  manifest.signingKey = { path: keystore, alias: 'piagent' };
  const version = Number(process.env.APP_VERSION || 1);
  manifest.appVersionCode = version;
  manifest.appVersionName = String(version);
  manifest.enableNotifications = true;
  manifest.fallbackType = 'customtabs';
  const dir = '/work/app';
  fs.rmSync(dir, { recursive: true, force: true });
  await new TwaGenerator().createTwaProject(dir, manifest, log);
  // Offer the app as the phone's assistant: long-pressing home (or the assistant gesture) sends
  // ACTION_ASSIST, and Android lists apps that handle it under Settings > Default apps > Digital assistant app.
  const androidManifest = path.join(dir, 'app/src/main/AndroidManifest.xml');
  const xml = fs.readFileSync(androidManifest, 'utf8');
  const launcher = xml.search(/<activity[^>]*android:name="LauncherActivity"/);
  if (launcher < 0) throw new Error('LauncherActivity not found in the generated manifest');
  const end = xml.indexOf('</activity>', launcher);
  const assist = `
            <intent-filter>
                <action android:name="android.intent.action.ASSIST" />
                <action android:name="android.intent.action.VOICE_COMMAND" />
                <category android:name="android.intent.category.DEFAULT" />
            </intent-filter>
        `;
  fs.writeFileSync(androidManifest, xml.slice(0, end) + assist + xml.slice(end));
  process.chdir(dir);
  const sdk = await AndroidSdkTools.create(process, config, jdk, log);
  await new GradleWrapper(process, sdk, dir).assembleRelease();
  const unsigned = path.join(dir, 'app/build/outputs/apk/release/app-release-unsigned.apk');
  await sdk.zipalign(unsigned, '/work/aligned.apk');
  await sdk.apksigner(keystore, pw, 'piagent', pw, '/work/aligned.apk', path.join(out, 'pi-agent.apk'));
  const listing = execFileSync(path.join(process.env.JAVA_HOME, 'bin/keytool'), ['-list', '-v', '-keystore', keystore, '-alias', 'piagent', '-storepass', pw]).toString();
  const sha = /SHA256:\s*([0-9A-F:]+)/.exec(listing)[1];
  fs.writeFileSync(path.join(out, 'assetlinks.json'), DigitalAssetLinks.generateAssetLinks(ID, sha));
  console.log('APK ready, signing key SHA-256', sha);
})().catch(error => { console.error(error); process.exit(1); });
