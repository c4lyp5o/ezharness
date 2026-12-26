# Let your agent use a web browser

Your agent can use web pages in a browser of its own: open them, read and see them, click, type and
scroll. It runs on your computer without a window.

This isn't the page where you chat with ezharness. For that, see [Use ezharness in your browser](browser.md).

You need:

- ezharness on a Linux computer, with [bubblewrap](install.md#the-sandbox) and Python 3
- about 300 MB of disk, and 400 MB of memory while it's in use
- a model that takes pictures, for pages that only draw, such as maps

**What's on the page goes to your AI model**, as text or as a picture.

## 1. Add the plugin

```sh
ezharness plugins add browser
```

Read what it shows, then answer `y`.

## 2. Download the browser

This gets Chromium from Google, about 120 MB.

```sh
python3 ~/.ezharness/plugins/browser/browser.py setup
```

You should see `Ready: Chromium` and its version. Run it again every few weeks: old browsers have known
security holes.

## 3. Try it

Ask your agent:

```text
Use your browser to find the opening hours of the national museum.
```

## What it can and can't do

- **It starts empty each time.** It has none of your logins, and forgets everything after 10 minutes without use.
- **It doesn't fill in passwords.** You can sign in for it, on the [live page](live-browser.md). There you also watch and stop it.
- **It can't download or upload files.**
- **It can't reach your own computer or network**, such as your router. ezharness only lets it out to public sites.
- **Some sites turn away browsers like this one.** It doesn't pretend to be something else.

To just read a page, your agent uses its own page reader, which is quicker.

## What needs a yes

Before buttons such as Pay, Send, Book or Delete, your agent has to ask for a yes, and say which site and button it's for.

- **In auto mode**, the [safety check](auto-mode.md) answers for you, by what you asked for.
- **In ask mode**, you answer.
- **With [full access](../README.md#give-the-agent-full-access)**, nothing asks, unless you used the browser yourself. Then the
  [live page](live-browser.md#what-it-asks-you) does.

It goes by the button's text, in English and Malay, so it can miss some. In a picture, it goes by what your
agent says is there.

## Not working?

| You see | Do this |
|---|---|
| "the browser isn't there yet" | Run the command in step 2. |
| "it needs libraries this computer doesn't have" | Install what the line names, then run step 2 again. |
| "that address can't be reached" | Check it in your own browser. If it's on your own network, this browser can't open it. |
| "covers element" | A cookie notice or a window is in the way. Ask your agent to close it first. |
| The page says you're a robot | Open that site yourself. |

## How it works

The browser runs in ezharness's sandbox, with no network of its own. Its only way out is a proxy of
ezharness, which refuses addresses on your computer and network. It can't see your files. Chromium's own
sandbox can't start inside ezharness's, so ezharness's is the wall around it.
