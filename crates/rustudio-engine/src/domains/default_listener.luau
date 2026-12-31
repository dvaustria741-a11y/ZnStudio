-- The client's default AudioListener, for a session without Roblox's
-- CoreScripts (which make it themselves; media_default.rs decides).
-- SoundService.DefaultListenerLocation, as that CoreScript reads it:
--   None       nothing
--   Camera     a listener in the CurrentCamera
--   Character  one in each character's PrimaryPart, turned as the camera is
--   Default    the camera's, only while the default voice chat is on
-- A listener is made once. A later change of the setting makes none twice.
local SoundService = game:GetService("SoundService")
local VoiceChatService = game:GetService("VoiceChatService")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local Location = Enum.ListenerLocation

local function wire(source, target)
    local w = Instance.new("Wire")
    w.SourceInstance = source
    w.TargetInstance = target
    w.Parent = source
end

local function speakers()
    local out = SoundService:FindFirstChildWhichIsA("AudioDeviceOutput", true)
    if not out then
        out = Instance.new("AudioDeviceOutput")
        out.Parent = SoundService
    end
    return out
end

local function listenAt(parent, out)
    local listener = Instance.new("AudioListener")
    listener.Parent = parent
    wire(listener, out or speakers())
end

local function listenAtCharacter(character)
    local root = character.PrimaryPart
    if not root then
        character:GetPropertyChangedSignal("PrimaryPart"):Once(function()
            listenAtCharacter(character)
        end)
        return
    end
    local ears = Instance.new("Attachment")
    ears.Parent = root
    local function turn()
        local camera = workspace.CurrentCamera
        if camera then
            local look = camera.CFrame.Rotation
            ears.WorldAxis = look.XVector
            ears.WorldSecondaryAxis = look.YVector
        end
    end
    turn()
    listenAt(ears)
    local beat, left
    beat = RunService.Heartbeat:Connect(turn)
    left = ears.AncestryChanged:Connect(function()
        if not ears:IsDescendantOf(game) then
            beat:Disconnect()
            left:Disconnect()
        end
    end)
end

local made = false
local function make()
    local where = SoundService.DefaultListenerLocation
    if made or where == Location.None then
        return
    end
    if where == Location.Character then
        local player = Players.LocalPlayer
        if not player then
            return
        end
        if player.Character then
            listenAtCharacter(player.Character)
        end
        player.CharacterAdded:Connect(listenAtCharacter)
    elseif where == Location.Camera then
        listenAt(workspace.CurrentCamera)
    elseif VoiceChatService.UseAudioApi == Enum.AudioApiRollout.Enabled and VoiceChatService.EnableDefaultVoice then
        local out = Instance.new("AudioDeviceOutput")
        listenAt(workspace.CurrentCamera, out)
        out.Parent = SoundService
    else
        return
    end
    made = true
end

make()
SoundService:GetPropertyChangedSignal("DefaultListenerLocation"):Connect(make)
VoiceChatService:GetPropertyChangedSignal("UseAudioApi"):Connect(make)
VoiceChatService:GetPropertyChangedSignal("EnableDefaultVoice"):Connect(make)
