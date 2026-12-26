# Turn on web search

Pick Tavily or Firecrawl, get an API key, and ask for a test search. Check the provider’s limits before using search in a daily digest.

Your agent can open web pages, but finding them needs a search service. ezharness comes with a
plugin for each of these two. **One is enough. If you have neither, take Tavily.**

| | Tavily | Firecrawl |
|---|---|---|
| finds pages | yes | yes |
| reads pages that are hard to open, and PDFs | no | yes |
| free each month | 1,000 credits | 1,000 credits |
| one search costs | 1 credit | 2 credits |
| one page costs | – | 1 credit; for a PDF, 1 more per page of it, and it reads 10 at most |

(Prices as of December 2026: [Tavily](https://docs.tavily.com/guides/api-credits),
[Firecrawl](https://docs.firecrawl.dev/billing).)

Follow this page from top to bottom. Where it says **tavily** or **TAVILY**, write **firecrawl** or
**FIRECRAWL** if you use that one. To use both, do steps 1 to 3 for each.

## 1. Get a key

Make an account and copy your API key:

- **Tavily:** [app.tavily.com](https://app.tavily.com). The key starts with `tvly-`.
- **Firecrawl:** [firecrawl.dev/app](https://www.firecrawl.dev/app). The key starts with `fc-`.

## 2. Save the key

Open ezharness's settings file. It's the one in your **home** folder, `~/.ezharness/.env`. A `.env` in
a project, or next to ezharness's source, doesn't work for this:

```sh
nano ~/.ezharness/.env
```

Add this line at the end, with your key. Mind the **two** underscores before `API_KEY`:

```sh
EZHARNESS_PLUGIN_TAVILY__API_KEY=tvly-your-key
```

Save with Ctrl+O and Enter, and leave with Ctrl+X. Don't put keys in a chat with your agent.

## 3. Add the plugin

Run this:

```sh
ezharness plugins add tavily
```

It shows what the plugin can reach: the network, and none of your files. Type **y**.

## 4. Restart

ezharness reads keys when it starts.

- **In the terminal:** close it and open it again.
- **In chat:** `systemctl --user restart ezharness-gateway`

## 5. Try it

Send your agent this:

> Search the web for the newest Rust release.

In chat, the progress card shows 🧩 `tavily/search`. Done!

## Good to know

- **What leaves your computer:** what your agent searches for goes to the service. With Firecrawl, so
  do the addresses of the pages it reads.
- **If both are on,** your agent picks one. To choose yourself, say so: "search with Tavily".
- **It costs nothing while it's off.** While it's on, each request to the model gets longer by about
  50 tokens for Tavily, or 100 for Firecrawl.
- **In ask mode,** your agent asks before it searches. **With `EZHARNESS_WEB=0`,** it can't search.
- **Turn it off:** `ezharness plugins disable tavily`. Turn it on again with `enable`.
- **Your own Firecrawl:** add its address, and leave out the key if it doesn't need one:
  `EZHARNESS_PLUGIN_FIRECRAWL__URL=http://localhost:3002`

## Not working?

| it says | do this |
|---|---|
| `… isn't set up` | The key is missing. Is the line from [step 2](#2-save-the-key) in `~/.ezharness/.env`, and not in another `.env`? Does it have two underscores and no spaces? Then [restart](#4-restart). |
| `… refused the key` | Copy the key again, then [restart](#4-restart). |
| `… credits are used up`, `limit is reached` | Wait for next month, use the other service, or pay for more. |
| `too many … at once` | Wait a minute. |
| `… can't be reached` | Check your internet connection, and whether the service is down. |
| `Nothing found.` | Try other words. |
| nothing, and it doesn't search | Run `ezharness plugins list`: it should say `on`. Then ask for it by name: "use tavily/search". |

Anything else: [plugin troubleshooting](plugins-troubleshooting.md).

**How it works:** [plugins runbook](plugins-runbook.md)
