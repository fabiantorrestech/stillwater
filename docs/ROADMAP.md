# Roadmap

Features considered for Stillwater after v0.1, drawn from Cold Turkey
(Blocker 4.9.2, Writer, Micromanager) and DigitalZen. Work happens on the
`feature/v0.2` branch, one milestone at a time.

## Picked for v0.2

| Milestone | Feature | Inspired by |
|---|---|---|
| V1 | Backup, export and import of settings and blocks | Cold Turkey, DigitalZen |
| V1 | Exceptions for normal blocks in the editor; app picker (installed / running); export a block's list | Cold Turkey, DigitalZen |
| V1 | Per-block action: redirect or overlay for sites, close or minimise for apps | DigitalZen |
| V1.5 | Adult lists in two strengths (everyday `preset:adult`, complete `preset:adult-mega` from StevenBlack/hosts, refreshed weekly) and your own web blocklists (`preset:custom-NAME`) | Cold Turkey, DigitalZen |
| V2 ✅ | Locks: restart lock, schedule lock, your own password, "never unlock while in force" | Cold Turkey, DigitalZen |
| V2 ✅ | Pause friction: daily pause limit and a delay before a pause starts | DigitalZen |
| V2 ✅ | Autostart: at sign-in, after sleep, daily at a time on chosen days, once (CLI) | Cold Turkey 4.6 |
| V3 ✅ | Gentle prompts for apps: the app is paused and the prompt pops up over it | Curbox |
| V3 ✅ | Allowances in minutes or hours per day, week or month | Cold Turkey 4.6 |
| V3 ✅ | Gentle prompts in front of an allowance: wait (seconds to days), state your intent (40 characters by default), visit length, visits per day, wait between visits; a full block wins over a prompt | Curbox |
| V3 ✅ | Week view of all blocks | Cold Turkey |
| V3 ✅ | More break types: typed-code breaks (even while locked, also from the block page), earned breaks, rolling allowance | Cold Turkey 4.6 |
| V4 ✅ | On-screen readout of time used / left and your intent: see-through, click-through, Ctrl+Shift to drag, adjustable font, sizes, colours, width, alignment | Curbox |
| V4 ✅ | Do Not Disturb settings: silence notifications during focus sessions and chosen blocks | DigitalZen |
| V4 ✅ | Pomodoro long breaks, auto-start toggle, sounds; no-stop-button mode; saved sessions | DigitalZen |
| V4 ✅ | On-screen countdowns (Pomodoro phase, timed blocks, blocks starting soon) in the readout | DigitalZen |
| V5 ✅ | Usage statistics (time per site and app, charts, export, retention) | Cold Turkey |
| V6 ✅ | YouTube channel allowlist; hide YouTube comments / chat / sidebar; Reddit NSFW blocking | DigitalZen, Cold Turkey |
| V6 ✅ | AI image blur on or off per block (e.g. only with the adult block) | — |
| V6 ✅ | Monk mode for apps (allow only chosen apps; others are minimised) | Cold Turkey Micromanager, DigitalZen |
| V7 ✅ | Block tamper tools while locked; protection levels; apps with their own web engine; browser allowlist; extra profiles are covered by browser policy (force-install applies to every profile; guest mode and adding people are off) | Cold Turkey, DigitalZen |
| V8 ✅ | Device blocks ("Frozen Turkey"): lock screen, log out or shut down for a set time (scheduled device blocks still to do) | Cold Turkey |
| V9 ✅ | Writer mode: full-screen writing you can't leave until a goal is met | Cold Turkey Writer |

## Not picked yet

- Goals checklist in focus sessions (DigitalZen)
- Launch apps and websites when a session starts (DigitalZen)
- Custom block-page text and quotes
- Different rules per user account on the machine (Cold Turkey Pro)
- Pick websites from open browser tabs (DigitalZen)
- Update checker, diagnostics recording, test-notification button (DigitalZen)
- Code lock shown as an image so it can't be copied by OCR (DigitalZen)
- "Pause for a cause" donation breaks (Cold Turkey)

## Excluded

Cloud sync, accounts, team focus, mobile apps, payments, money locks and
"roast"/social-shame locks: Stillwater stays local and free.
