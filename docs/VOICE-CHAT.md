# Voice chat

Players in the same rustudio session can talk to each other: in a networked
playtest, on a paired device, and between the client windows of a local test
with several players. A place uses it with Roblox's own API
([AudioDeviceInput](https://create.roblox.com/docs/reference/engine/classes/AudioDeviceInput),
[VoiceChatService](https://create.roblox.com/docs/reference/engine/classes/VoiceChatService)).

**rustudio can't join Roblox's voice chat.** Roblox's voice servers only accept
Roblox's own client. In rustudio you never hear players who are in Roblox, and
they never hear you. `VoiceChatService:IsVoiceEnabledForUserIdAsync` still
asks Roblox about the account and says nothing about rustudio's voice chat.

## Your microphone

- You start muted. Click Roblox's microphone button in the top bar to speak,
  and again to mute. If the CoreScripts are off, the microphone is on from the
  start, once you allowed it.
- rustudio asks the first time you unmute, or without the CoreScripts the first
  time a place could use your microphone. Until you allow it, it stays off. The answer is kept: **Studio Settings > rustudio >
  Privacy > Microphone** changes it. The standalone `rustudio-player` doesn't
  save settings, so it asks in each run.
- It is on only during Play, while the place has a voice for your player that
  isn't muted and that somebody or something can hear: another player, or an
  audio object of the place such as an AudioSpeechToText. Playing alone with
  the default voice leaves it off.
- While it is on, a button says so: Roblox's in the top bar, or rustudio's own
  at the top of the game whenever Roblox's isn't on the screen. Both do the
  same. A place can't cover rustudio's and can't turn the microphone on by
  itself.
- Roblox's button is there while you have a voice in the session. If you don't
  allow the microphone, it goes away. In the Esc menu, People can mute the
  other players.
- It closes when you stop Play, mute it, take the permission back or pause
  the game for a second.
- It is never used while editing, in headless runs, screenshots, tests and
  benchmarks, or in a playtest that a program (`rustudio mcp`) or the
  `--play` option started.
- With several client windows on one computer, the focused one has it. The other
  windows play what you say, and stay silent otherwise.
- macOS, iOS and Android ask for their own permission too.

What you say goes to the computer that runs the session, encrypted, and from
there to the players who may hear you. It isn't recorded.

A place that wires your microphone to an AudioSpeechToText also asks another
question: whether its sound may go to Roblox to be turned into text. The
two questions never show at the same time. If you say no to either one, nothing
is sent to Roblox, and the microphone isn't opened for speech-to-text.

Use headphones: rustudio doesn't remove the echo of your speakers, and with
several clients on one computer your voice comes out of the others.

## What a place can do

- `UseAudioApi = Enabled` and `EnableDefaultVoice` on: each player gets an
  AudioDeviceInput (in the Player) wired to an AudioEmitter in its character,
  again after each respawn. `DefaultDistanceAttenuation` picks the curve.
- `UseAudioApi` off and `EnableDefaultVoice` on: the same without objects. Voices
  come from the characters and are heard up to 80 studs away.
- `EnableDefaultVoice` off: only the AudioDeviceInputs the place makes.
- The server decides who hears a player from `Muted`, `AccessType` and
  `SetUserIdAccessList` of that player's AudioDeviceInputs, and doesn't send the
  voice to anyone else. Set them from server scripts.
- `Active` is true while the player's microphone is on.
- Players don't hear themselves out of their own character. They do
  through other wires, as in Roblox.

## Limits

- Voice is Opus at 32 kbit/s mono. The delay is about 0.15 to 0.25 s plus the
  network's (an estimate).
- Push-to-talk with `Muted` reopens the microphone each time, which can cut
  the first moment of what you say.
- The browser version has no microphone yet.
