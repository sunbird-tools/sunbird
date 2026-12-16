# VolumeBooster 0.4.2

Turn up a quiet Go Live stream while keeping the speaker's voice at a
comfortable level. VolumeBooster extends the two sliders already in Phoenix.
**Phoenix saves the individual levels. VolumeBooster saves only the multiplier.**

**Windows x64** · The runtime checks the client and media code at load time.
The voice and audio locators and the isolated media test passed on Phoenix
2.0.101321, 2.0.101652, 2.0.101989 and 2.0.102170. The live call checks
used VolumeBooster 0.4.0 on 2.0.101321 and 2.0.101652. **Playback on
2.0.101989 and 2.0.102170 is still unverified.**

The [WASM plugin](../plugins/volume-booster/src/lib.rs) needs the matching
[desktop runtime](../crates/runtime-desktop/src/voice_native.rs). The
`min_sunbird` field lets older loaders hold back the component. It does
not select a particular Discord version.

## Using the controls

1. Enable **volume-booster** in **Sunbird → Plugins**. It starts disabled.
   Restart Discord if prompted. If the banner is unavailable, switch to
   another settings page to see the prompt.
2. Right-click a participant for **User Volume**. While watching their
   broadcast, right-click the stream for **Stream Volume**. The player
   toolbar has a separate control that keeps its usual range.
3. To change the maximum, click the gear on the plugin card and adjust
   **Multiplier**. Reopen the volume menu to see the new limit. You can
   change this during a call. A dropdown offers the same choices if the
   settings slider is unavailable.

The default **2×** gives both sliders a maximum of **400%**. Raising the
maximum leaves the current levels alone. For example, a voice at 100% and
a stream at 350% keep those values when you switch from 2× to 3×.

| Multiplier | 1× | 1.5× | 2× | 2.5× | 3× | 3.5× | 4× | 4.5× | 5× |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Maximum | 200% | 300% | 400% | 500% | 600% | 700% | 800% | 900% | 1000% |

### Lowering the limit or turning the plugin off

Lowering the limit caps the displayed level and the next playback conversion.
An active stream or voice may need a slider adjustment before you hear the
change. Disabling the plugin returns both menus to a 200% maximum.

Neither action rewrites all saved levels. To reset a specific boost, move
that slider back to 200% or below while the plugin is active. Adjust voice
and stream separately.

## How Native First works

### One owner for individual levels

Phoenix already has separate settings for a participant's voice and their
Go Live audio. The runtime uses the native writer for each. There is no
second participant database to migrate or reconcile, and no separate
per-person gain setting to restore on rejoin.

The [SDK](../crates/sdk/src/lib.rs) exposes the saved values through
`voice_volume_raw` and `stream_volume_raw`. These report settings.
They cannot tell you what gain the mixer is currently applying.

### What changes above 200%

The [conversion](../crates/sdk/src/native_scale.rs) keeps Phoenix's curve
through 200%. Above that point the slider advances in 1% steps along a
linear extension. Raising the maximum changes the range of selectable
values, so a saved 350% has the same meaning at 2× and 3×.

| Slider | Raw level (approx.) | How it is calculated |
| --- | ---: | --- |
| 200% | 199.5262 | Phoenix's native curve |
| 400% | 399.0525 | Twice the raw level at 200% |
| 600% | 598.5787 | Three times the raw level at 200% |

For extended levels the runtime divides the capped raw value by 100.
At 400% this gives a calculated playback gain of about 3.9905. This
calculation does not measure perceived loudness. If an open menu sends a
value above a newly lowered limit, the runtime applies the new limit first.

[Vencord's VolumeBooster](https://github.com/Vendicated/Vencord/blob/main/src/plugins/volumeBooster/index.ts)
inspired the multiplier and the separation between local and synced levels.

### Keeping boosts local

- **Sending settings.** The [upload filter](../crates/runtime-desktop/src/voice_sync.rs)
  caps raw levels at 200 on a copy. Phoenix keeps the original local values.
  The outbound upload guard normalizes percent-encoded and dot-segment paths
  on `Rewrite` hooks and plugin PATCHes through `send` and `send_as`, and accepts
  valid hook replacements on initially empty bodies.
  Each occurrence of a voice or stream level is checked independently.
  Repeated maps and duplicate participant IDs can be sent together with
  unrelated edits. Incoming merges still require unambiguous entries.
  If a settings-proto/1 PATCH cannot be checked (for example, truncated
  protobuf or an invalid level), the entire upload is refused. Sending only
  part of it could acknowledge changes the server never received. The first
  refusal logs a warning without the settings payload.
- **Receiving settings.** The [merge](../crates/runtime-desktop/src/voice_sync/incoming.rs)
  reads Phoenix's [account cache](../crates/runtime/src/store.rs) in read-only
  mode. It matches the account, participant and audio source. A mute update
  can therefore take effect without replacing a local boost. Unknown protobuf
  fields are preserved. Only complete snapshots can restore missing entries.
  When another plugin has a response hook, the worker also prepares a copy
  of the original response with local levels restored. If the hook times out,
  the network thread uses that copy only if it is ready and the owner still
  matches. Otherwise it delivers the original without waiting for SQLite.
  A volume change made while the hook is waiting may be newer than this copy.
- **When a merge is skipped.** A busy or unavailable SQLite cache, or an
  ambiguous account, leaves the incoming update unchanged. That update can
  overwrite a local boost. Updates without an explicit account require a
  single owner both before and after the merge.

On an opted-in start, incoming protection begins during preparation.
A temporary hold covers WASM reload and automatic retry delays through
asynchronous initialization. Cancelling a pending retry releases its hold.
The first read of a READY frame fixes the decision for subsequent reads.
Incoming protection stays active at 1× and while audio loads. After startup,
releasing the last hold stops incoming merging and restores the stock
slider limits. Phoenix can still include saved boosts in a later upload.
For the rest of that process, the outgoing filter continues to cap those
values on a copy. Starting with the plugin disabled leaves the filter off.

### Startup and recovery

Preparation requires an installed component, explicit consent and a normal
start. The runtime checks the client, manifest, platform, version requirements,
component structure, lifecycle exports and settings sync support. A staged
replacement due on this start defers preparation until the next restart.

On the Windows builds checked so far, Phoenix loads its media DLL and then looks up
the first audio interface. Sunbird redirects only that load call after
checking its resolved Windows import. It forwards the original arguments
and waits for the Windows call to return before inspecting the module.
There is no forced load or startup wait for the plugin. Verification and
installation still take time on the thread that first loads the engine,
which may run during startup.

If Phoenix loads audio before plugin initialization finishes, the same
saved opt-in that allows control preparation permits media preparation at
stock gain. That permission expires on the first volume request or when
the plugin host finishes starting, whichever comes first. After that,
installation requires a live volume request tracked in `voice_native`'s own
lifecycle state (independent of `holds::HELD` lock contention).
Only a live request can raise the limit, regardless of load order.

A two-thread load gate rejects an already mapped DLL when no load is in flight
and never holds locks across `LoadLibraryExW`, so concurrent calls through this
site share one installation result before Phoenix can request the interface.
The runtime checks the loaded module against the companion path, retains the
module, and validates both limits and the converter in memory.
The locator checks the order of the load and interface lookup (including
single-caller outlined load helpers when the compiler splits them out, as on
2.0.101989), the export name, the caller count, and direct calls (rejecting
tail jumps on hooked call sites). The runtime verifies both Windows imports. On Phoenix 2.0.101321, a
static binary audit confirmed that `discord_media_core.dll` runs a no-op user
`DllMain` with zero media-engine or audio-thread reachability before
`dme_get_interface`, and that Phoenix serializes the load through a `OnceLock`.
There is no version or file hash allowlist. These checks cannot prove
that a future client still uses this path exclusively or that its calling
conventions are unchanged.

A missed initialization window leaves audio at 200% until restart. There is no
background retry against a running media engine. A failed installation
can leave earlier changes in place until exit. The runtime keeps the
stock ceiling and requests a restart if the plugin is active.

The [menu cache](../crates/runtime-desktop/src/voice_native/menu_cache.rs)
keeps up to 1,024 menu fingerprints in process memory until the limit changes.
It stores no volume levels and leaves native keys untouched. The first lookup
after invalidation discards a cached result using Phoenix's drop routine.
A static binary audit on 2.0.101321 confirmed that `menu_cache` receives an
owned cloned `Entity` handle with a `NonZeroU32` niche and that Phoenix's
miss-path insert performs `retain`-based stale eviction.
Cache identity and ownership of the returned element remain build-specific
assumptions on other builds.

## What was verified

Manual checks used the dev-fast runtime on Windows 11 x64. Listening results
are subjective. Hashes are SHA-256 prefixes. Checks used Phoenix
2.0.101321 unless otherwise noted.

### Latest live check · 0.4.0 on Phoenix 2.0.101652

With DLL `F57BACDC92A6` and WASM `FED5C71F7768`, Phoenix started without
errors or a restart prompt. At 2×, both sliders reached 400%. The tester
heard a difference between 200% and 400% for both voice and Go Live audio.

### Offline checks on the current Windows builds

On 2.0.102170, all 205 checks in `sigscan check` passed, including both
volume locators. On 2.0.101989, both focused volume checks passed. The
isolated test loaded the packaged media DLL on each build and exercised
the converter at stock and extended limits. These checks do not launch
the client or play audio.

### Earlier startup on Phoenix 2.0.101989

The dev-fast DLL (`F57BACDC92A6`) and media module loaded with WASM
`FED5C71F7768` installed. Sunbird reported critical startup failures in
`access_gate`, `gpui`, `settings` and `modal`. Neither the sliders nor
playback were verified in a call on this build.

### Earlier live check · 0.4.0 on Phoenix 2.0.101321

This check predates the load guard simplification.
The same DLL (`BE2DC7ECE4EF`) and WASM (`FED5C71F7768`) ran on both starts.
Neither start showed a plugin error or restart prompt.

- At 3×, both sliders reached 600%. The tester heard changes in both voice
  and Go Live audio while comparing 200%, 400% and 600%.
- Switching to 2× during the call lowered both limits to 400%. Voice stayed
  at 250% and the stream at 350%.
- After quitting from the tray and relaunching, the multiplier was still 2×.
  Before either slider moved, both limits showed 400% and the menus still
  showed 250% for voice and 350% for the stream.
- Disabling the plugin returned both limits to 200%. Re-enabling it restored
  both 400% limits and the 250% and 350% levels without a restart.

### Earlier live checks

| Build | Check | Observed result |
| --- | --- | --- |
| 0.4.0 (DLL `A88850F09A2A`, WASM `0054A398EC0B`) | Phoenix 2.0.101652, separate installation | The saved 3× multiplier carried over. Both sliders reached 600% without a restart prompt or plugin error. The tester heard changes in voice and stream volume. |
| 0.4.0 (DLL `A88850F09A2A`, WASM `0054A398EC0B`) | Startup and playback | With the plugin already enabled, no restart prompt appeared. Both sliders reached 400% at 2×. The tester heard a difference between 200% and 400% for both voice and Go Live. Switching to 3× raised both limits to 600% without restarting. |
| 0.4.0 (DLL `A88850F09A2A`, WASM `0054A398EC0B`) | Full restart | After quitting from the tray and relaunching the same test DLL, the multiplier was still 3×. Before moving either slider, the tester saw 250% voice and 350% stream for the same participant. |
| 0.4.0 (DLL `93133C2A0025`, WASM `3CE4696E65D1`) | Live multiplier change with a different participant | Before either slider moved, voice showed 100% and stream 200% at 2×. Switching to 3× raised both limits from 400% to 600% without changing either displayed level. |

<details>
<summary>Earlier builds, including restart and safe mode checks</summary>

| Build | Check | Observed result |
| --- | --- | --- |
| 0.4.0 (local DLL, SHA-256 prefix `193EDCD2E7D5`) | Startup with plugin off and first activation | Both menus stopped at 200% with the plugin off and 3× saved. Enabling it immediately showed one banner with Restart Now and Later while Plugins was still open. |
| 0.4.0 (local DLL, SHA-256 prefix `193EDCD2E7D5`) | Restart banner controls | Changing from 3× to 2× kept a single banner. Disabling the plugin removed it and enabling it again brought it back. After selecting Later, reopening settings did not repeat the prompt. |
| 0.4.0 (local DLL, SHA-256 prefix `193EDCD2E7D5`) | One-time safe mode | VolumeBooster remained enabled in saved settings at 2×. Plugins were off for this session and both voice and stream menus stopped at 200%. |
| 0.4.0 (local DLL, SHA-256 prefix `193EDCD2E7D5`) | Normal start after safe mode | Both limits returned to 400% at 2×, but both controls showed 3% before any adjustment. The tester had checked other participants in safe mode. The local snapshot was checked only after manually restoring 250% voice and 350% stream, so the cause and timing remain unknown. |
| 0.4.0 (local DLL, SHA-256 prefix `193EDCD2E7D5`) | Safe mode retest | Both menus showed 200% in safe mode. Read-only checks before, during and after safe mode and after normal startup found the same saved levels. At 2×, the menus showed 250% voice and 350% stream before either slider moved. The earlier 3% result did not recur. |
| 0.4.0 (`d94a80ea`) | First activation | The restart prompt appeared after reopening settings. Restart Now loaded the installed Sunbird DLL. Relaunching with the test launcher restored the dev-fast DLL. |
| 0.4.0 (`d94a80ea`) | Voice and stream playback | At 2× (key `4`), both sliders reached 400%. The tester heard a change in loudness for both voice and stream audio. |
| 0.4.0 (`d94a80ea`) | Stream rejoin | After leaving and reopening the same stream, the menus still showed 350% for the stream and 100% for voice. |
| 0.4.0 (`d94a80ea`) | Live multiplier change | Switching from 2× to 3× without restarting raised both limits to 600%. The tester heard a difference above 400% during the 400% → 500% → 600% → 400% voice comparison. Stream volume stayed at 350%. |
| 0.4.0 (`d94a80ea`) | In-session toggle | At 3×, disabling the plugin lowered both menu limits to 200%. Enabling it again restored both limits to 600% without restarting. |
| 0.4.0 (`d94a80ea`) | Local mute and call rejoin | Voice stayed at 250% and stream at 350% after muting and unmuting the participant, then again after rejoining the call and reopening the stream. |
| 0.4.0 (`d94a80ea`) | Full restart at 3× | After quitting Phoenix from the tray and relaunching with the same dev-fast DLL, the multiplier stayed at 3×. Before either slider moved, voice showed 250%, stream showed 350% and both limits were 600%. |
| 0.3.0 | Stream menu | The slider reached 400% at 2×. |
| 0.3.0 | Same participant, two controls | Stream 350% and voice 150% survived reopening both menus and leaving and rejoining the stream. |
| 0.3.0 | Full online restart | The multiplier stayed at 2.5×, both limits were 500%, stream stayed at 350% and voice at 150%. |
| 0.2.0 | Multiplier | The nine marks appeared with 2× selected. Voice limits changed without restart, including 200% and 1000%. Reopening settings retained the selection. |
| 0.1.0 | Enable after login | Enabling after login allowed 350%. Disabling and re-enabling switched the menu between 200% and 400%. |
| 0.1.0 | Two participants | Voice levels of 400% and 250% stayed independent through local mute, unmute and call rejoin. |
| 0.1.0 | Voice playback | After rejoining, 200% was quieter than the initial 400%. Returning to 400% restored the initial loudness. |
| 0.1.0 | Two devices | The second device showed 200% while the main client showed 350%. After setting 50% remotely, the main client retained 350% through an online restart. |

</details>

On 2.0.101652, lowering a loud stream from 600% to about 250% sometimes
produced a brief drop followed by a perceived rebound. The difference was
clearer on quieter audio. The cause is unknown.

The 0.3.0 stream was silent. For 0.4.0, the exact gain remains unmeasured.
The tester could not tell whether the saved boost took effect immediately
after rejoining, before touching the slider.
The two-device observation cannot prove a particular update arrived
or establish the exact bytes uploaded. The release DLL and failure recovery
remain untested in a live call.

### Remaining listening checks

- With quiet, steady stream audio and 2× selected, keep voice at 100%.
  Set the stream to 350%, leave and rejoin. Listen before touching the
  slider, then lower it to 200% and compare with the initial level.

## Acceptance checks

- Start with the plugin off. Check the stock menu, enable the plugin and
  check for one restart banner without reopening settings. Changing the
  multiplier should leave that banner in place. Disabling the plugin should
  remove it. Re-enable the plugin and check that the banner returns.
  Select **Later** and verify that reopening settings does not repeat the prompt.
- After restarting, compare 200% and 400% on a quiet speaker. Reopen the menu,
  toggle the plugin off and on, mute and unmute, then reconnect. Verify that
  another participant retains a different level.
- Start with the plugin disabled, then enable it without restarting.
  Open a stream and confirm stock limits. Restart with it enabled. Open
  both menus for two participants before cycling 2×, 3×, off and on.
  Check each limit on the first visit after each change. Confirm that
  dragging still works and that reopening the gear retains the selection.
- Repeat the [stream check](#remaining-listening-checks) above. Restart once with the plugin disabled
  and once in safe mode. Both starts should leave native audio untouched.

## SDK compatibility

Only the `volume-booster` plugin may request a native playback ceiling,
including through the legacy name. Other plugins can still request
`preserve-voice-volume` for synchronization alone.

The SDK and desktop runtime share [VolumeLimit](../crates/sdk/src/native_scale.rs).
Saved choices use integer half steps from 2 through 10. Rust callers of
the experimental `NativeVoiceScale` API should use `VolumeLimit::DEFAULT`
for 2× or `VolumeLimit::from_steps` for a configured ceiling. The multiplier
only changes the ceiling. All limits use the same conversion. The original
`native-voice-volume` name still selects 2×. The SDK manifest accepts
`sliders: ["multiplier"]` to opt a select into the desktop slider UI.
The labels must be evenly spaced finite numbers in increasing order.
The saved choice keys stay unchanged. Unsupported controls, invalid
ranges and ordinary selects keep the dropdown.

## Reproducing the checks

From the repository root with the Windows development toolchain configured,
build the matching desktop runtime and package the plugin.

```powershell
cargo +stable-x86_64-pc-windows-gnu build --profile dev-fast --locked -p phoenix-loader -p phoenix-inject -p sigscan
cargo +stable-x86_64-pc-windows-gnu run --profile dev-fast --locked -p plugin-pack -- --dev plugins/volume-booster --out target/volume-pr
```

Use a disposable profile connected to [Microcord](../scripts/microcord/README.md)
for live testing. Install `target/volume-pr/volume-booster.wasm` in the test
client's Sunbird plugins directory. Quit Phoenix from the tray and launch
the development build with the isolated test environment still set:

```powershell
.\target\dev-fast\phoenix-inject.exe --discord "<discord-app-dir>" "$PWD\target\dev-fast\phoenix.dll"
```

Replace `<discord-app-dir>` with the test installation's app directory.
The project's Windows CI image cannot exercise voice playback.

For local builds, select **Later** when prompted, quit Phoenix from the tray,
and run the launch command again so the same local DLL stays in use.

### Automated checks

The `"native voice volume"` locator is registered in
`LOCATORS`, direct `call` validation rejects tail jumps, and the media loader
check covers both inlined calls and single-caller outlined helpers (re-verified
offline on 2.0.101652 and 2.0.101989). The executable
check uses the participant key, cache calls and slider construction to
identify the menu independently of its labels. The media check follows the
converter call and checks the gain field relative to the participant command
tag. The voice writer has four indexed callers, the stream writer and menu one
each; a different count fails the executable check. On Windows x64, standalone
`sigscan <Discord.exe> check` skips an absent sibling `discord_media_core.dll`
unless `--only "native voice audio"` is explicitly requested, while checking
it automatically when present.
To isolate the upstream account-selection test from local roaming preferences,
set `LIBDISCORD_ROAMING_DIR` to an empty test directory for the test process.

To exercise the media install in isolation, set `SUNBIRD_TEST_PHOENIX_EXE`
to the absolute path of Discord.exe from a trusted package and run the test
once per package in a fresh process. It loads the companion DLL, checks both
patch sites, calls the converter at stock and extended limits and rejects
a second load. It does not start Discord or measure audible output.

```powershell
cargo test --profile dev-fast --locked -p phoenix-runtime-desktop --lib isolated_media_install -- --ignored --test-threads=1
```

The scale tests cover all 3,600 extended step and limit combinations.
Desktop tests also pass all 800 integer inputs from 201% through 1000%
through each of the eight extended ceilings, including out-of-range steps.
They check the raw level, displayed step and calculated playback gain.
These calculations do not measure mixer output or timing on rejoin.
Sync tests cover separate voice and stream entries for one user, missing
values, mute changes and upload limits, including percent-encoded and
dot-segment path normalization on `Rewrite` hooks and plugin-sent
`discord::send` PATCHes as well as valid hook replacements on initially empty
bodies. Mixed edits also exercise nested message length changes and
preservation of unknown fields. Windows tests exercise a locked temporary
cache and recovery after unlocking, the `voice_native` lifecycle state and
two-thread load gate (already-mapped refusal, failed-load rollback, and
concurrent entry without holding locks across `LoadLibraryExW`), and
`phoenix-sigs` tail-jump rejection. Mixed upload tests check that a truncated
field after the audio data prevents the entire upload. Both 0.4.0 scenarios passed on Ubuntu with Windows event names for `d94a80ea`. They
check limit changes and multiplier persistence without playing audio.
Run the [plugin scenarios](../crates/plugin-harness/tests/plugins/volume_booster.rs)
on a Unix host with the Windows build as the event source. The script
discovers all scenarios before filtering, so it also needs a checkout of
[sunbird-tools/plugins](https://github.com/sunbird-tools/plugins).

```sh
nu scripts/test-plugins.nu --windows /path/to/Discord.exe --plugins-repo /path/to/plugins volume_booster
```

```powershell
# Use a separate PowerShell session for tests only.
$env:LIBDISCORD_ROAMING_DIR = "$PWD\target\empty-roaming"
New-Item -ItemType Directory -Force $env:LIBDISCORD_ROAMING_DIR | Out-Null
$env:SUNBIRD_TEST_VOLUME_WASM = "$PWD\target\volume-pr\volume-booster.wasm"
cargo +stable-x86_64-pc-windows-gnu test --profile dev-fast --locked -p phoenix-sigs -p phoenix-runtime -p phoenix-runtime-desktop -p sunbird-sdk
cargo +stable-x86_64-pc-windows-gnu clippy --profile dev-fast --locked -p phoenix-loader -p sunbird-sdk -p sigscan -- -D warnings
$phoenixApp = Join-Path $env:LOCALAPPDATA 'DiscordPhoenix\app'
.\target\dev-fast\sigscan.exe "$phoenixApp\Discord.exe" check --only 'native voice volume'
.\target\dev-fast\sigscan.exe "$phoenixApp\discord_media_core.dll" check --only 'native voice audio'
```
