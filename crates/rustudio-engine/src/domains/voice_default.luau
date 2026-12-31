-- The default voice of VoiceChatService (EnableDefaultVoice with UseAudioApi
-- Enabled): each player gets an AudioDeviceInput and speaks through an
-- AudioEmitter on its character. Runs once on the server when Play starts.
-- https://create.roblox.com/docs/reference/engine/classes/VoiceChatService#UseAudioApi
local legacyMin: number, legacyMax: number = ...
local Players = game:GetService("Players")
local VoiceChatService = game:GetService("VoiceChatService")

local function speakThrough(character: Model, input: AudioDeviceInput)
	local emitter = Instance.new("AudioEmitter")
	if VoiceChatService.DefaultDistanceAttenuation == Enum.VoiceChatDistanceAttenuationType.Legacy then
		emitter.DistanceAttenuationMode = Enum.DistanceAttenuationMode.LinearSquared
		emitter.DistanceAttenuationBounds = NumberRange.new(legacyMin, legacyMax)
	end
	local wire = Instance.new("Wire")
	wire.SourceInstance = input
	wire.TargetInstance = emitter
	-- (under the emitter, so it goes with the character)
	wire.Parent = emitter
	emitter.Parent = character
end

local function giveVoice(player: Player)
	local input = Instance.new("AudioDeviceInput")
	input.Player = player
	input.Parent = player
	player.CharacterAdded:Connect(function(character)
		speakThrough(character, input)
	end)
	if player.Character then
		speakThrough(player.Character, input)
	end
end

Players.PlayerAdded:Connect(giveVoice)
for _, player in Players:GetPlayers() do
	giveVoice(player)
end
