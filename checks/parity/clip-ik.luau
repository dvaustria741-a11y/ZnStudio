-- Run from Studio's edit-mode Command Bar in an empty place.
local noCollisions = Enum.IKCollisionsMode.NoCollisions

local function runCube(stiffness)
    local cube = Instance.new("Part")
    cube.CFrame = CFrame.new(0, 10, 0)
    cube.Size = Vector3.one
    cube.CanCollide = false
    cube.Parent = workspace
    local goal = cube.CFrame * CFrame.new(1, 0, 0) * CFrame.Angles(math.rad(45), 0, 0)
    workspace:IKMoveTo(cube, goal, stiffness, stiffness, noCollisions)
    local pitch = cube.CFrame:ToOrientation()
    print("cube", stiffness, string.format("%.8f, %.5f", cube.Position.X, math.deg(pitch)))
    cube:Destroy()
end

local function join(a, b, x, y, hinge)
    local at0, at1 = Instance.new("Attachment"), Instance.new("Attachment")
    at0.Position = Vector3.new(x, y, 0)
    at0.Parent = a
    at1.Position = at0.WorldPosition - b.Position
    at1.Parent = b
    local motor = Instance.new("Motor6D")
    motor.Enabled = false
    motor.Part0, motor.Part1 = a, b
    motor.C0, motor.C1 = at0.CFrame, at1.CFrame
    motor.Parent = b
    local joint = Instance.new(hinge and "HingeConstraint" or "BallSocketConstraint")
    joint.Attachment0, joint.Attachment1 = at0, at1
    joint.LimitsEnabled = true
    joint.UpperAngle = hinge and 135 or 170
    if hinge then
        joint.LowerAngle = 0
    end
    joint.Parent = b
end

local function runArms(case, stiffness, rotating, pinned)
    local model = Instance.new("Model")
    local function part(name, x, y, width, height, anchor)
        local p = Instance.new("Part")
        p.Name = name
        p.Size = Vector3.new(width, height, 1)
        p.Anchored = anchor or false
        p.CFrame = CFrame.new(x, 10 + y, 0)
        p.CanCollide = false
        p.Parent = model
        return p
    end

    local torso = part("UpperTorso", 0, 0, 2, 2, pinned == "torso")
    for _, s in {-1, 1} do
        local side = s < 0 and "Left" or "Right"
        local upper = part(side .. "UpperArm", 1.5 * s, 0.5, 1, 1)
        local lower = part(side .. "LowerArm", 1.5 * s, -0.5, 1, 1)
        local hand = part(side .. "Hand", 1.5 * s, -1.25, 1, 0.5, pinned == "hand" and s == -1)
        join(torso, upper, 1.5 * s, 1, false)
        join(upper, lower, 0, -0.5, true)
        join(lower, hand, 0, -0.5, false)
    end
    model.Parent = workspace
    local hand = model.RightHand
    local target = if rotating then hand.CFrame * CFrame.Angles(math.rad(45), 0, 0)
        else hand.CFrame + Vector3.new(0, 0.5, -1)
    for i = 1, 20 do
        workspace:IKMoveTo(hand, target, stiffness, stiffness, noCollisions)
        if i == 1 or i == 5 or i == 20 then
            local line = case .. " " .. i
            for _, p in {torso, model.LeftHand, model.RightUpperArm, model.RightLowerArm, hand} do
                local x, y, z = p.CFrame:ToOrientation()
                line ..= string.format("  %.5f,%.5f,%.5f / %.2f,%.2f,%.2f",
                    p.Position.X, p.Position.Y - 10, p.Position.Z, math.deg(x), math.deg(y), math.deg(z))
            end
            print(line)
        end
    end
    model:Destroy()
end

print(version())
runCube(0.01)
runCube(0.7)
runArms("torso", 0.01, false, "torso")
runArms("pin", 0.01, false, "hand")
runArms("free", 0.01, false, nil)
runArms("rot", 0.7, true, "hand")
