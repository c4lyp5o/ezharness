# Let your agent use your phone

Your agent can open apps on your Android phone, read the screen, tap, type and scroll. ezharness stays
on your computer. A small app on the phone does what it asks, after you allow it.

You need:

- ezharness on a Linux computer, with Python 3 and OpenSSL
- a phone with Android 11 or newer
- both on the same network, or on the same VPN when you're away
- the ezharness app for Android: `ezharness-1.1.0.apk` on the
  [releases page](https://github.com/c4lyp5o/ezharness/releases). Or [build it yourself](../DEVELOPER.md#the-android-app)

**What's on the screen goes to your AI model**, as text or as a picture. Don't allow apps you wouldn't want it to see,
such as your bank's.

## 1. Add the plugin

```sh
ezharness plugins add phone
```

Read what it shows, then answer `y`.

## 2. Install the app

1. Download the APK on your phone, and open it.
2. Android may ask whether this source can install apps. Allow it.

You should see **Let your agent use your phone**.

## 3. Pair them

1. On your computer, run:

   ```sh
   python3 ~/.ezharness/plugins/phone/phone.py pair
   ```

2. In the app, choose **Pair with a computer** and type the code.
3. If the app doesn't find your computer, type the address that the command shows.
4. Choose **Pair**.

You should see `Paired with` and your phone's name on the computer.

## 4. Turn on phone access

1. In the app, choose **Open settings**.
2. Choose ezharness and turn it on. Android warns that it can see and control the screen, because it can.
3. If the switch is grey, go back and choose **Open App info**. Tap **⋮**, then **Allow restricted
   settings**, and try again.

## 5. Try it

Ask your agent:

```text
Open the clock on my phone and set a timer for 10 minutes.
```

You should see a question on the phone: **Let it use Clock?** After you allow it, a bar at the top says
**Agent is using Clock**, with a **Stop** button.

## Games, and apps it can't read

Your agent reads the texts and buttons on the screen. Games, and some maps, only draw pictures. There it
looks at the screen instead, and taps and swipes by what it sees. Your model has to take pictures.

Ask for it like anything else:

```text
Open my game, collect the daily reward and stop before it costs anything.
```

- **It's slow.** Each step takes a few seconds, so it suits menus and rewards, not fast play.
- **It costs more** than reading texts.
- **It can miss a Buy button.** In a picture, the phone goes by what your agent says it taps. A payment
  through the Play Store still asks you.
- **Many online games ban automation.** That can cost you your account.

A picture shows only the app in front, not your notifications or the keyboard. It isn't taken while
a password is on the screen, or when the app doesn't allow it.

## What it asks you

- **Before it uses an app:** *Allow this time* lasts until it's done. *Always allow* lasts until you
  change it under **Apps**. Settings and the Play Store ask each time.
- **Before final steps**, such as Send, Pay, Install or Delete. It goes by the button's text, in English and
  Malay, so it can miss some. You can turn this off in the app's settings.
- **With [full access](../README.md#give-the-agent-full-access)**, it still asks on the phone. To change that,
  turn on **Follow full access** in the app's settings. Then it doesn't ask while full access is on, not even before
  Pay. A message or a web page on the screen could trick your agent, and nothing would ask you. Apps set
  to **Never** stay off limits, and **Stop** still works.
- **In ask mode**, ezharness itself also asks before each step. [The modes](auto-mode.md#modes)

It can't use a locked phone, answer Android's permission questions, or read or type passwords. When an
app asks for a permission, such as the camera, you answer it on the phone.

It can install apps from the Play Store, after you allow the Play Store and say yes to **Install**. For
an APK file, only you can press **Install**.

**Stop** ends everything until you choose **Allow again** in the app.

**Activity** in the app lists what it did. The list stays on the phone and leaves out what it typed.

## Not working?

| You see | Do this |
|---|---|
| "Can't reach …" while pairing | Check that `phone.py pair` is still running and both are on the same network. If the computer has a firewall, open port 47821 for your network, for TCP and UDP. |
| "Waiting for …" in the app | That's normal while ezharness isn't using the phone. It connects within about 15 seconds once your agent does, if the screen is on. |
| The agent says the phone isn't connected | Unlock the phone and open the app. If it happens often, open **Settings** in the app and follow what it says under **Battery**. |
| "Not your computer" | The computer's key changed, or its address now belongs to another one. Pair again if you know why. |
| The agent sees an empty screen | The app may only draw pictures, like a game. Ask it to look at the screen. |
| "this app doesn't know `look`" | Install the newest ezharness app on your phone. |

To disconnect a phone for good, choose **Unpair** in the app's settings, and on the computer run:

```sh
python3 ~/.ezharness/plugins/phone/phone.py phones
python3 ~/.ezharness/plugins/phone/phone.py forget NAME
```

## How it works

The phone connects to your computer on port 47821, never the other way around. The connection is
encrypted, and the phone only accepts the computer it paired with. The code proves both ends to each
other: someone in between can't pair without it. It works once, for 10 minutes, and five wrong tries end it.

To use it away from home without a VPN, put a reverse proxy in front that passes TLS on unopened, and
limit how many connections it takes. The phone refuses a proxy that opens the connection. When you pair,
type the proxy's address, such as `phone.example.com:443`.

ezharness only listens on that port while it runs with this plugin, from the first time the agent uses it.
