# Watch your agent's browser, or take over

The live page shows what your agent does in its web browser. You can stop it, or use the browser yourself,
for example to sign in to a site.

You need the [`browser` plugin](web-browser.md), set up.

## 1. Open the live page

```sh
python3 ~/.ezharness/plugins/browser/browser.py live
```

You should see `Open this in your own browser` and a link. Open it on the same computer, and keep the
command running.

**Whoever has the link can use your agent's browser.** It stays the same each time. For a new one, end the
command with Ctrl+C and run it again with `--new-key`.

## 2. Watch

Ask your agent for something on the web. The page shows it as it happens, and **Recent** says what it did.

Choose **Stop** to end it at once. Your agent can't use the browser until you choose **Allow again**.

## 3. Sign in to a site

1. Ask your agent to open the site.
2. Choose **Take over**. You should see `You have the browser`.
3. Sign in, with your own mouse and keyboard. On a phone, tap a field and type below the page.
4. Choose **Give back**, and tell your agent to go on.

While you have the browser, your agent can't use, read or see it. What you type goes to the site. It isn't
saved, and your AI model doesn't get it.

**After that, your agent can read what you can on that site**, and it goes to your AI model. Don't sign in
where that's a problem, such as your bank.

## What it asks you

Once you've used the browser yourself, it may be signed in as you. So before steps like Pay, Send and Delete,
the live page asks you too, also while [full access](../README.md#give-the-agent-full-access) is on. If the page
isn't open, your agent can't take the step.

Turn on **Follow full access** if it shouldn't ask here while full access is on.

It goes by the button's text, in English and Malay, so it can miss some.

## Stay signed in

Your logins go when the browser closes, after 10 minutes without use.

- **Keep me signed in** keeps them on this computer, in `~/.ezharness/plugin-data/browser`. Whoever can read
  your files there could use them, and your backups have them too. The browser starts again when you turn it on.
- **Forget all** closes the browser and removes them.

## Open it from another device

The page only opens on this computer, because what you type there can be a password. For another device, put an
HTTPS reverse proxy in front, and tell it the address:

```sh
python3 ~/.ezharness/plugins/browser/browser.py live --public https://live.example.com
```

It listens on `127.0.0.1:47822`. If the proxy needs another address, add `--listen` and keep that port private.
The proxy has to pass on `Host` and `Origin` as they are.

Without a proxy, use an SSH tunnel. Run this on the other device, then open the link there:

```sh
ssh -L 47822:127.0.0.1:47822 you@my-server
```

## Not working?

| You see | Do this |
|---|---|
| "No browser yet" | ezharness isn't using the plugin yet. Ask your agent for something on the web. |
| "can't listen on 127.0.0.1:47822" | It runs already. Use that one, or choose another port with `--listen 127.0.0.1:PORT`. |
| "Paste your key" | Open the whole link, or paste the part after `#`. |
| "Open it at the address that `browser.py live` printed." | Use that address. Behind a proxy, check `--public` and that the proxy passes on `Host`. |
| The site refuses your login | Some sites turn away browsers like this one. It doesn't pretend to be something else. |

## How it works

The browser stays in ezharness's sandbox, and still can't reach your own network, download or upload, also when
you use it. The live page is a small web server outside the sandbox. The two talk through a file in the plugin's
private folder. The page's link holds a key, which your own browser swaps for a cookie.
