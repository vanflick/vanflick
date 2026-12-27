#!/usr/bin/env bun
// Synthetic answers for a debug build's replay (no request to YouTube), for measuring the table with many full rows:
//   bun packages/measure/src/table-fixtures.ts --out <dir> [--rows 500]
// writes <dir>/search: first.json and one continuation page per further 20 rows (named by the FNV-1a hash of its token,
// as ytsearch.rs replays them; every fourth page has a Shorts shelf), and <dir>/enrich: details.json, social.json and
// streams.json, answers for every video (enrich.rs replaces TITLE with the video id). The sizes follow real masked
// answers: a description of about 1.5 KB, 15 tags, 21 formats, 2 caption tracks.
// --varied writes one details answer per video instead (dates, likes, lengths and views that differ, titles YouTube
// translated, Chinese, Japanese and Korean text), so sorting and filtering have something to do: every ninth video hides
// its likes, video 7 is private, and with --refuse <n> the answer for video n is a bot check.
// --shorts puts a Shorts shelf (videos 5 and 6) on the first page too: YouTube gives a Short's channel only in its details,
// which here name the channel of video 1 for the first and none for the second.
// Start the debug app with <PREFIX>_SEARCH_REPLAY=<dir>/search, <PREFIX>_ENRICH_REPLAY=<dir>/enrich and
// <PREFIX>_FEED_REPLAY=<dir>/feed (one channel's feed with 12 videos, or --feed <n>, one every five hours), and
// <PREFIX>_ACCOUNT_REPLAY=<dir>/account (a made-up history of 30 videos, one of them twice, and a Watch Later of 8).
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const argv = process.argv.slice(2);
const opt = (n: string, d?: string): string => {
  const i = argv.indexOf(`--${n}`);
  const v = i >= 0 ? argv[i + 1] : d;
  if (v === undefined) throw new Error(`--${n} is required`);
  return v;
};
const out = opt("out");
const rows = Number(opt("rows", "500"));
const varied = argv.includes("--varied");
const shorts = argv.includes("--shorts");
const refuse = Number(opt("refuse", "-1"));
const search = join(out, "search");
const enrich = join(out, "enrich");
mkdirSync(search, { recursive: true });
mkdirSync(enrich, { recursive: true });

const fnv = (s: string): string => {
  let h = 0xcbf29ce484222325n;
  for (const b of new TextEncoder().encode(s)) h = ((h ^ BigInt(b)) * 0x100000001b3n) & 0xffffffffffffffffn;
  return h.toString(16).padStart(16, "0");
};
const id = (n: number): string => `v${String(n).padStart(4, "0")}aaaaaa`.slice(0, 11);
const words = "tokyo night walk station rain city lights train market river shrine bridge tower alley neon".split(" ");
const text = (n: number, len: number): string => {
  let s = "";
  for (let i = 0; s.length < len; i++) s += `${words[(n * 7 + i * 3) % words.length]} `;
  return s.trim();
};

const channelId = (n: number): string => `UC${String(n % 37).padStart(22, "c")}`;

const video = (n: number) => ({
  videoRenderer: {
    videoId: id(n),
    title: { runs: [{ text: `Result ${n}: ${text(n, 50)}` }] },
    ownerText: {
      runs: [
        {
          text: `Channel ${n % 37}`,
          navigationEndpoint: {
            browseEndpoint: {
              browseId: channelId(n),
              canonicalBaseUrl: `/@channel${n % 37}`,
            },
          },
        },
      ],
    },
    lengthText: { simpleText: `${1 + (n % 59)}:${String(n % 60).padStart(2, "0")}` },
    viewCountText: { simpleText: `${(n * 7919) % 1000000} views` },
    publishedTimeText: { simpleText: `${1 + (n % 11)} days ago` },
    detailedMetadataSnippets: [{ snippetText: { runs: [{ text: text(n + 1, 120) }] } }],
    badges: n % 3 ? [] : [{ metadataBadgeRenderer: { style: "BADGE_STYLE_TYPE_SIMPLE", label: "4K" } }],
    ownerBadges: n % 5 ? [] : [{ metadataBadgeRenderer: { style: "BADGE_STYLE_TYPE_VERIFIED" } }],
  },
});
const short = (n: number) => ({
  shortsLockupViewModel: {
    entityId: `shorts-shelf-item-${id(n)}`,
    onTap: { innertubeCommand: { reelWatchEndpoint: { videoId: id(n) } } },
    overlayMetadata: {
      primaryText: { content: `Short ${n} #tokyo` },
      secondRow: { metadataParts: [{ text: { content: "7.5K views · 1d ago" } }] },
    },
  },
});

let n = 0;
let page = 0;
let name = "first";
while (n < rows) {
  const items: object[] = [];
  const start = n;
  while (n < Math.min(rows, start + 20)) {
    if (page % 4 === (shorts ? 0 : 3) && n === start + 5 && n + 2 <= rows) {
      items.push({ gridShelfViewModel: { contents: [short(n), short(n + 1)] } });
      n += 2;
    } else items.push(video(n++));
  }
  const token = `EpMDEgZ0b2t5bxpage${String(page + 1).padStart(4, "0")}`;
  const sections: object[] = [{ itemSectionRenderer: { contents: items } }];
  if (n < rows)
    sections.push({ continuationItemRenderer: { continuationEndpoint: { continuationCommand: { token } } } });
  const body =
    page === 0
      ? {
          contents: {
            twoColumnSearchResultsRenderer: { primaryContents: { sectionListRenderer: { contents: sections } } },
          },
        }
      : { onResponseReceivedCommands: [{ appendContinuationItemsAction: { continuationItems: sections } }] };
  writeFileSync(join(search, `${name}.json`), JSON.stringify(body));
  name = fnv(token);
  page++;
}

if (varied) {
  const original = ["東京の夜を歩く", "서울 밤 산책", "雨夜漫步", "Night walk 🌃"];
  for (let i = 0; i < rows; i++) {
    const day = new Date(Date.UTC(2026, 11, 20) - ((i * 37) % 700) * 86400_000 - i * 60_000);
    const owner = shorts && i === 5 ? 1 : i % 37;
    const full = {
      playabilityStatus: { status: "OK" },
      videoDetails: {
        videoId: id(i),
        title: i % 3 ? `Result ${i}: ${text(i, 50)}` : `${original[i % original.length]} ${i}`,
        lengthSeconds: String(60 * (1 + (i % 59)) + (i % 60)),
        keywords: [words[i % words.length], `tag${i % 4}`],
        shortDescription: text(i, 200),
        viewCount: String((i * 7919) % 1000000),
        ...(shorts && i === 6 ? {} : { author: `Channel ${owner}`, channelId: channelId(owner) }),
      },
      microformat: {
        playerMicroformatRenderer: {
          category: i % 2 ? "Travel & Events" : "Music",
          publishDate: day.toISOString(),
          ...(shorts && i === 6 ? {} : { ownerProfileUrl: `http://www.youtube.com/@channel${owner}` }),
          ...(i % 9 ? { likeCount: String((i * 613) % 5000) } : {}),
        },
      },
    };
    const gone = { playabilityStatus: { status: "LOGIN_REQUIRED", reason: "This video is private" } };
    const bot = { playabilityStatus: { status: "LOGIN_REQUIRED", reason: "Sign in to confirm you're not a bot" } };
    writeFileSync(join(enrich, `details-${id(i)}.json`), JSON.stringify(i === refuse ? bot : i === 7 ? gone : full));
  }
}

const tags = Array.from({ length: 15 }, (_, i) => `${words[i % words.length]}${i}`);
writeFileSync(
  join(enrich, "details.json"),
  JSON.stringify({
    playabilityStatus: { status: "UNPLAYABLE", reason: "The page needs to be reloaded." },
    videoDetails: {
      videoId: "TITLE",
      title: "Original title of TITLE, 東京 散歩 4K",
      lengthSeconds: "2395",
      keywords: tags,
      shortDescription: text(3, 1500),
      viewCount: "123456",
      author: "Some Channel",
      channelId: channelId(0),
      isLiveContent: false,
    },
    microformat: {
      playerMicroformatRenderer: {
        category: "Travel & Events",
        ownerProfileUrl: "http://www.youtube.com/@channel0",
        publishDate: "2026-12-20T05:35:50-08:00",
        uploadDate: "2026-12-20T05:35:50-08:00",
        isShortsEligible: false,
        likeCount: "2900",
      },
    },
  }),
);
writeFileSync(
  join(enrich, "social.json"),
  JSON.stringify({
    contents: {
      twoColumnWatchNextResults: {
        results: {
          results: {
            contents: [
              {
                videoSecondaryInfoRenderer: {
                  owner: {
                    videoOwnerRenderer: {
                      subscriberCountText: { simpleText: "1.66M subscribers" },
                      badges: [{ metadataBadgeRenderer: { style: "BADGE_STYLE_TYPE_VERIFIED" } }],
                    },
                  },
                },
              },
            ],
          },
        },
      },
    },
    engagementPanels: [
      {
        engagementPanelSectionListRenderer: {
          panelIdentifier: "engagement-panel-comments-section",
          header: { engagementPanelTitleHeaderRenderer: { contextualInfo: { runs: [{ text: "1.2K" }] } } },
        },
      },
    ],
  }),
);
const formats: object[] = [];
for (const [h, c] of [
  [2160, "vp09.00.50.08"],
  [2160, "av01.0.12M.08"],
  [1440, "vp09.00.50.08"],
  [1080, "avc1.640028"],
  [1080, "vp09.00.40.08"],
  [720, "avc1.64001F"],
  [480, "avc1.4D401E"],
] as const)
  formats.push({ mimeType: `video/mp4; codecs="${c}"`, height: h, fps: 30 });
for (const c of ["mp4a.40.2", "opus"]) formats.push({ mimeType: `audio/mp4; codecs="${c}"` });
// Every video in Japanese, as its automatic captions tell; video 2 has two dubs beside a marked original (and automatic
// captions for each), video 3 is music without captions.
const streams = (name: string, sound: object[], captionTracks: object[]) =>
  writeFileSync(
    join(enrich, `${name}.json`),
    JSON.stringify({
      playabilityStatus: { status: "OK" },
      streamingData: { adaptiveFormats: [...formats, ...sound] },
      captions: { playerCaptionsTracklistRenderer: { captionTracks } },
    }),
  );
const auto = (languageCode: string) => ({ languageCode, kind: "asr" });
streams("streams", [], [{ languageCode: "en" }, auto("ja")]);
streams(
  "streams-v0002aaaaaa",
  [
    ["de-DE.10", "German (DE)"],
    ["en-US.4", "English (US) original"],
    ["ja.10", "Japanese"],
  ].map(([id, displayName]) => ({ mimeType: 'audio/webm; codecs="opus"', audioTrack: { id, displayName } })),
  [auto("de"), auto("en"), auto("ja")],
);
streams("streams-v0003aaaaaa", [], []);
// A channel's feed, for <PREFIX>_FEED_REPLAY=<dir>/feed.
const entry = (i: number) =>
  `<entry><yt:videoId>f${String(i).padStart(4, "0")}aaaaaa</yt:videoId><yt:channelId>UC${"f".repeat(22)}</yt:channelId>` +
  `<title>New video ${i}: ${text(i, 40)}</title><published>${new Date(Date.now() - (i + 1) * 5 * 3600_000).toISOString()}</published></entry>`;
mkdirSync(join(out, "feed"), { recursive: true });
writeFileSync(
  join(out, "feed", "feed.xml"),
  `<feed><title>Some Channel</title>${Array.from({ length: Number(opt("feed", "12")) }, (_, i) => entry(i)).join("\n")}</feed>`,
);
// The history and Watch Later of nobody, as the extractor lists them, for <PREFIX>_ACCOUNT_REPLAY=<dir>/account.
const account = join(out, "account");
mkdirSync(account, { recursive: true });
const listed = (kind: string, i: number) => ({
  id: `${kind}${String(i).padStart(4, "0")}aaaaaa`,
  title: `${kind === "h" ? "Watched" : "Saved"} ${i}: ${text(i, 30)}`,
  channel: `Channel ${i % 5}`,
  channel_id: `UC${String(i % 5).repeat(22)}`,
  duration: 100 + ((i * 397) % 3000),
  view_count: (i * 7919) % 100_000,
});
const history = Array.from({ length: 30 }, (_, i) => listed("h", i));
history.splice(9, 0, listed("h", 2)); // watched twice
writeFileSync(join(account, "history.json"), JSON.stringify({ entries: history }));
writeFileSync(
  join(account, "watch_later.json"),
  JSON.stringify({ entries: Array.from({ length: 8 }, (_, i) => listed("w", i)) }),
);
console.log(JSON.stringify({ search, enrich, rows, pages: page }));
