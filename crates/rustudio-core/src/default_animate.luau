-- Classic character controller for runs without installed avatar content
-- (Android, iOS, Web, and desktop without a local Roblox Studio install).
-- Matches Roblox's Animate script behavior: live slot/AnimationId reloads,
-- walk/run speed blending + AdjustSpeed, toolnone/toolslash/toollunge tool
-- animations, swim/climb speed scaling, and PlayEmote.
local character = script.Parent
local humanoid = character and character:FindFirstChildOfClass("Humanoid")
if not humanoid then return end
local animator = humanoid:FindFirstChildOfClass("Animator") or Instance.new("Animator", humanoid)
local random = Random.new()

local function choose(name)
    local slot = script:FindFirstChild(name)
    if not slot then return nil end
    local chosen, total = nil, 0
    for _, clip in slot:GetChildren() do
        if clip:IsA("Animation") then
            local weight = clip:FindFirstChild("Weight")
            local amount = if weight and weight:IsA("NumberValue") then weight.Value else 1
            if amount > 0 then
                total += amount
                if not chosen or random:NextNumber() * total < amount then chosen = clip end
            end
        end
    end
    return chosen
end

local function heightScale()
    if not humanoid.AutomaticScalingEnabled or humanoid.RigType ~= Enum.HumanoidRigType.R15 then
        return 1.0
    end
    local damp = script:FindFirstChild("ScaleDampeningPercent")
    local raw = humanoid.HipHeight / 2.0
    if raw <= 0.1 then return 1.0 end
    if damp and damp:IsA("NumberValue") then
        local d = math.max(damp.Value, 0.01)
        return math.max(1.0 + (raw - 1.0) * d, 0.2)
    end
    return math.max(raw, 0.2)
end

local active, activeId, current, emote
local walkTrack, walkId
local lastMoveSpeed = 0

local function stopWalkBlend(fade)
    if walkTrack then
        local w = walkTrack
        walkTrack, walkId = nil, nil
        w:Stop(fade or 0.1)
    end
end

local function stop(fade)
    local previous = active
    active, activeId, current, emote = nil, nil, nil, nil
    if previous then previous:Stop(fade or 0.1) end
    stopWalkBlend(fade)
end

local function play(name, fade, force)
    local clip = name and choose(name)
    local clipId = if clip then clip.AnimationId else nil
    if not force and current == name and not emote and activeId == clipId then
        return active
    end
    stop(fade or 0.1)
    if not clip then return nil end
    local track = animator:LoadAnimation(clip)
    track.Priority = Enum.AnimationPriority.Core
    track.Looped = name ~= "jump"
    track:Play(fade or 0.1)
    active, activeId, current = track, clipId, name
    return track
end

local function playLocomotion(speed)
    lastMoveSpeed = speed
    local scale = heightScale()
    local runSpeedBase = if humanoid.RigType == Enum.HumanoidRigType.R15 then 16.0 else 14.5
    local walkSpeedBase = 6.4

    if speed <= 0.75 * scale then
        play("idle", 0.2)
        return
    end

    local runClip = choose("run") or choose("walk")
    local walkClip = choose("walk")
    local sameClip = not walkClip or (runClip and walkClip.AnimationId == runClip.AnimationId)

    local runTrack = play("run", 0.15)
    if not runTrack then
        runTrack = play("walk", 0.15)
        if runTrack then
            runTrack:AdjustSpeed(math.max(speed / (walkSpeedBase * scale), 0.1))
        end
        return
    end

    local relSpeed = speed / (runSpeedBase * scale)
    if humanoid.RigType == Enum.HumanoidRigType.R15 and not sameClip and walkClip then
        -- Blend walk -> run smoothly between walkSpeedBase and 0.8 * runSpeedBase (matching Studio R15 Animate).
        local lo = walkSpeedBase * scale
        local hi = 12.8 * scale
        local runWeight = math.clamp((speed - lo) / math.max(hi - lo, 0.01), 0.001, 1.0)
        local walkWeight = math.max(0.001, 1.0 - runWeight)

        if not walkTrack or walkId ~= walkClip.AnimationId then
            stopWalkBlend(0.1)
            local wt = animator:LoadAnimation(walkClip)
            wt.Priority = Enum.AnimationPriority.Core
            wt.Looped = true
            wt:Play(0.15, walkWeight, math.max(speed / lo, 0.1))
            walkTrack, walkId = wt, walkClip.AnimationId
        else
            walkTrack:AdjustWeight(walkWeight, 0.1)
            walkTrack:AdjustSpeed(math.max(speed / lo, 0.1))
        end
        runTrack:AdjustWeight(runWeight, 0.1)
        runTrack:AdjustSpeed(math.max(relSpeed, 0.1))
    else
        stopWalkBlend(0.1)
        runTrack:AdjustWeight(1.0, 0.1)
        runTrack:AdjustSpeed(math.max(relSpeed, 0.1))
    end
end

-- Tool animations (`toolnone`, `toolslash`, `toollunge`) run on an independent
-- track so equipping a Tool raises the right arm without interrupting locomotion,
-- and game Tool animations at Action+ priority cleanly override toolnone.
local toolTrack, toolSlot, toolAnimConn, currentTool
local function stopToolAnim(fade)
    if toolTrack then
        local t = toolTrack
        toolTrack, toolSlot = nil, nil
        t:Stop(fade or 0.1)
    end
end

local function playToolSlot(slotName, priority, looped)
    local clip = choose(slotName)
    if not clip then
        stopToolAnim(0.1)
        return
    end
    stopToolAnim(0.1)
    local t = animator:LoadAnimation(clip)
    t.Priority = priority
    t.Looped = looped
    t:Play(0.1)
    toolTrack, toolSlot = t, slotName
    if not looped then
        t.Stopped:Once(function()
            if toolTrack == t and currentTool and currentTool.Parent == character then
                playToolSlot("toolnone", Enum.AnimationPriority.Idle, true)
            end
        end)
    end
end

local function handleToolAnimValue(val)
    if not val or not val:IsA("StringValue") or val.Name ~= "toolanim" then return end
    local action = val.Value
    val:Destroy()
    if action == "Slash" then
        playToolSlot("toolslash", Enum.AnimationPriority.Action, false)
    elseif action == "Lunge" then
        playToolSlot("toollunge", Enum.AnimationPriority.Action, false)
    elseif action == "None" then
        playToolSlot("toolnone", Enum.AnimationPriority.Idle, true)
    end
end

local function refreshTool()
    local tool = character:FindFirstChildOfClass("Tool")
    if tool == currentTool then return end
    if toolAnimConn then
        toolAnimConn:Disconnect()
        toolAnimConn = nil
    end
    currentTool = tool
    if not tool then
        stopToolAnim(0.1)
        return
    end
    playToolSlot("toolnone", Enum.AnimationPriority.Idle, true)
    local existing = tool:FindFirstChild("toolanim")
    if existing then handleToolAnimValue(existing) end
    toolAnimConn = tool.ChildAdded:Connect(handleToolAnimValue)
end

local state = Enum.HumanoidStateType
local poses = {
    [state.Jumping] = "jump",
    [state.Freefall] = "fall",
    [state.Climbing] = "climb",
    [state.Seated] = "sit",
}

local function update()
    local now = humanoid:GetState()
    local moving = humanoid.MoveDirection.Magnitude > 0
    if now == state.Running or now == state.Landed then
        if not moving and emote then return end
        if moving then
            playLocomotion(if lastMoveSpeed > 0.75 then lastMoveSpeed else humanoid.WalkSpeed)
        else
            lastMoveSpeed = 0
            play("idle", 0.2)
        end
    elseif now == state.Swimming then
        if moving then
            local t = play("swim", 0.2)
            if t then t:AdjustSpeed(math.max(lastMoveSpeed / 10.0, 0.5)) end
        else
            play("swimidle", 0.2)
        end
    elseif now == state.Climbing then
        local t = play("climb", 0.1)
        if t then t:AdjustSpeed(if moving then math.max(lastMoveSpeed / 5.0, 0.2) else 0) end
    else
        play(poses[now], 0.1)
    end
end

-- Watch Animate's StringValue slots & Animation children so runtime AnimationId
-- overrides (from game scripts or avatar animation packages) apply immediately.
local slotConns = {}
local function onSlotChanged(slotName)
    if slotName == current or (slotName == "walk" and current == "run") then
        if current == "run" or current == "walk" then
            playLocomotion(if lastMoveSpeed > 0.75 then lastMoveSpeed else humanoid.WalkSpeed)
        elseif current then
            play(current, 0.1, true)
        end
    elseif slotName == toolSlot and currentTool then
        playToolSlot(slotName, Enum.AnimationPriority.Idle, true)
    end
end

local function watchSlot(slot)
    if not slot:IsA("StringValue") then return end
    local name = slot.Name
    local function watchAnim(child)
        if child:IsA("Animation") then
            table.insert(slotConns, child:GetPropertyChangedSignal("AnimationId"):Connect(function()
                onSlotChanged(name)
            end))
        end
    end
    for _, child in slot:GetChildren() do watchAnim(child) end
    table.insert(slotConns, slot.ChildAdded:Connect(function(child)
        watchAnim(child)
        onSlotChanged(name)
    end))
    table.insert(slotConns, slot.ChildRemoved:Connect(function()
        onSlotChanged(name)
    end))
end
for _, child in script:GetChildren() do watchSlot(child) end
table.insert(slotConns, script.ChildAdded:Connect(watchSlot))

local playEmote = script:FindFirstChild("PlayEmote")
if playEmote and playEmote:IsA("BindableFunction") then
    playEmote.OnInvoke = function(action)
        local clip = if type(action) == "string" then choose(action) else action
        if typeof(clip) ~= "Instance" or not clip:IsA("Animation") or current ~= "idle" then
            return false
        end
        stop(0.1)
        local track = animator:LoadAnimation(clip)
        active, activeId, emote = track, clip.AnimationId, track
        track.Stopped:Once(function()
            if emote == track then
                active, activeId, emote = nil, nil, nil
                update()
            end
        end)
        track:Play(0.1)
        return true, track
    end
end

local conns = {
    humanoid.StateChanged:Connect(update),
    humanoid.Running:Connect(function(speed)
        local now = humanoid:GetState()
        if now == state.Running or now == state.Landed then
            if speed > 0.75 then
                playLocomotion(speed)
            else
                lastMoveSpeed = 0
                if not emote then play("idle", 0.2) end
            end
        end
    end),
    humanoid.Climbing:Connect(function(speed)
        lastMoveSpeed = math.abs(speed)
        local t = play("climb", 0.1)
        if t then t:AdjustSpeed(speed / 5.0) end
    end),
    humanoid.Swimming:Connect(function(speed)
        lastMoveSpeed = speed
        if speed > 1.0 then
            local t = play("swim", 0.2)
            if t then t:AdjustSpeed(speed / 10.0) end
        else
            play("swimidle", 0.2)
        end
    end),
    character.ChildAdded:Connect(function(child)
        if child:IsA("Tool") then refreshTool() end
    end),
    character.ChildRemoved:Connect(function(child)
        if child:IsA("Tool") then refreshTool() end
    end),
}

local function cleanup()
    stop(0)
    stopToolAnim(0)
    if toolAnimConn then
        toolAnimConn:Disconnect()
        toolAnimConn = nil
    end
    for _, c in conns do c:Disconnect() end
    for _, c in slotConns do c:Disconnect() end
end

humanoid.Died:Connect(cleanup)
script.Destroying:Connect(cleanup)

refreshTool()
update()
