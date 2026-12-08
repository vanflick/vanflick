# Network: which proxy the app uses

VanFlick follows the Mac's own proxy settings (System Settings > Network > the connection > Details > Proxies), like any Mac app, and not the proxy variables of whatever program started it. One setting, `network.proxy`, changes that.

## Why

On 2026-12-08 every search failed with "YouTube did not answer the search ((7) Failed to connect to 127.0.0.1 port 51208 ...)". The app had been started with `open` from an agent's shell, and `open` hands the caller's environment to the app: its environment held `HTTPS_PROXY=http://127.0.0.1:51208` and a `NO_PROXY` list, the agent sandbox's own proxy, which was gone as soon as that agent ended. curl and yt-dlp read `HTTPS_PROXY` by themselves, so every request went to a dead port. The Mac itself had no proxy configured (`scutil --proxy`). Started again with a clean environment (`env -i HOME=… USER=… open -a VanFlick`), the same search worked at once.

## The setting

One key in `[network]`, following the usual layers (built-in default, `settings.toml`, `settings.d/`, `hosts/<computer>.toml`, `settings.local.toml`):

```toml
[network]
# "system" (built-in default), "env", "none", or a proxy URL.
proxy = "system"
```

| Value                                         | Route                                                                                                                                                                                                                                  |
| --------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `system`                                      | macOS's network settings for each address: the web and secure web proxies, a SOCKS proxy, the exceptions list ("Bypass proxy settings for these hosts") and "Exclude simple hostnames", and a proxy auto-configuration (PAC) file      |
| `env`                                         | The proxy variables of the environment the app was started with, as curl reads them: `https_proxy`, `HTTPS_PROXY`, `all_proxy`, `ALL_PROXY` (and `http_proxy` for plain HTTP), with `no_proxy` / `NO_PROXY` (`*`, a host, or a domain) |
| `none`                                        | Always a direct connection                                                                                                                                                                                                             |
| a URL (`http://host:port`, `socks5://…`, ...) | Always this proxy (`http`, `https`, `socks5`, `socks5h`, `socks4`, `socks4a`)                                                                                                                                                          |

Any other value is a settings error, as for every key.

## What gets the route

Every connection the app makes, each told explicitly:

| Who                                                        | How                                                                                                                      |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| Search pages and channel pages (the system's curl)         | `--proxy <URL>`, or `--noproxy '*'` for a direct connection (so neither the environment nor a `~/.curlrc` proxy applies) |
| yt-dlp (resolving a video, account lists, search fallback) | `--proxy <URL>`, or `--proxy ""`, yt-dlp's direct connection; `extractor.args` come after it and can still override it   |
| The yt-dlp updater (GitHub's releases API and downloads)   | as for curl above                                                                                                        |
| The video and audio streams (GStreamer's HTTP source)      | its `proxy` property, set for each source from its own address (playbin3's `source-setup`)                               |

So that nothing else decides, each VanFlick process takes the proxy variables (`http_proxy`, `https_proxy`, `all_proxy`, `no_proxy`, in any case) out of its own environment as the first thing it does, before any thread or library starts, and sets `GIO_USE_PROXY_RESOLVER=dummy`, so GLib's default proxy resolver (used by GStreamer's HTTP source when its `proxy` property is empty) is the direct one. No child program sees the variables. The variables are kept aside and handed to VanFlick's own child processes (the player and the updater) in one private variable, `<PREFIX>_INHERITED_PROXY`, so `env` means the environment the app was started with in all of them; other programs never get it.

## PAC files

With a PAC file set in the system settings (by address, or "Automatic proxy configuration"), CFNetwork's own PAC engine runs it for each address (`CFNetworkExecuteProxyAutoConfigurationURL` or `...Script`), at most 10 seconds, and its first usable answer is taken: `DIRECT`, a web proxy, or a SOCKS proxy. Fallbacks after the first answer are not tried. If the PAC file cannot be fetched or run, the app connects directly and `status.network.from` says why. Answers from the system settings, PAC included, are kept for a minute per scheme and host.

Not supported: automatic proxy discovery (WPAD, "Auto proxy discovery" in the settings) when no PAC address is set, and proxy passwords kept by the system settings (a user name and password can be given in an explicit `network.proxy` URL instead).

## Status and errors

`vanflick status` (and the socket's `status`) has `network`; `vanflick config show` prints the same without the app:

```json
"network": {
  "proxy": null,
  "from": "system settings",
  "setting": "system",
  "environment": ["HTTPS_PROXY", "NO_PROXY"],
  "environment_followed": false
}
```

`proxy` is the route to YouTube's address (null: direct), `from` where it came from (`system settings`, `system settings (PAC <address>)`, the variable's name such as `HTTPS_PROXY`, `network.proxy`, or why there is none). `environment` lists the names (never the values) of the proxy variables the app was started with, which reach no connection unless the setting is `env`. A user name and password in a proxy URL are shown as `***`.

When a connection to the proxy fails, the error names the proxy and where it came from instead of only the tool's words, for example:

> the search could not reach YouTube: the proxy <http://127.0.0.1:51208> from HTTPS_PROXY did not answer (Failed to connect to 127.0.0.1 port 51208 after 0 ms: Couldn't connect to server)

## Starting the app in tests and installs

Tests and installs start the installed app with a clean environment, the way the Dock does: `moon run player:launch` (`scripts/launch-macos.sh`) runs `env -i HOME=… USER=… open -a <app>` and then reads the app's environment with `ps eww`; if any proxy variable reached it, it quits the app again and fails. `moon run player:install` starts the app through the same script when a copy was running before (or with `--launch`). Never start the app for a test with a bare `open`.

## Checked on 2026-12-08 (MacBook, Apple silicon, no proxy in the system settings)

| Run                                                                                                    | Result                                                                                                                                                                                         |
| ------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Installed app started with `open` and a dead `HTTPS_PROXY=http://127.0.0.1:51208` (nothing listening), default setting | `status.network`: `proxy` null, `from` "system settings", `environment` ["NO_PROXY", "HTTPS_PROXY"]; a search worked: 1 request, 384 ms                                    |
| A second instance with the same dead variable and `network.proxy = "env"`                              | The search failed at once: "the search could not reach YouTube: the proxy http://127.0.0.1:51208 from HTTPS_PROXY did not answer ((7) Failed to connect to 127.0.0.1 port 51208 ...)" |
| `vanflick resolve` with the same variable and `env`                                                    | "the extractor could not reach YouTube: the proxy http://127.0.0.1:51208 from HTTPS_PROXY did not answer (ERROR: ... 'Unable to connect to proxy' ...)"                                |
| `moon run player:launch` against the app started with the dead variable                                | It saw `NO_PROXY,HTTPS_PROXY` in the app's environment, quit it, started it with `env -i`, and found no proxy variable after the launch                                                     |

The app's original environment, as `ps eww` shows it, still lists the variables it was started with: the app removes them from its live environment, which `ps` does not show. That is why the launch script, not the app, is the check that the environment was clean.
