-- Refraction around foreground occluders, over contrasting stripes.
local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 45
camera.CFrame = CFrame.lookAt(Vector3.new(0, 18, 26), Vector3.new(0, 1, 0))
local l = game.Lighting
l.ClockTime = 14
l.Brightness = 2
l.Ambient = Color3.new(.5,.5,.5)
l.OutdoorAmbient = l.Ambient
l.EnvironmentDiffuseScale = 0
l.EnvironmentSpecularScale = 0
local function panel(x,y,z,w,h,d,c)
    local p = Instance.new("Part")
    p.Size = Vector3.new(w,h,d)
    p.CFrame = CFrame.new(x,y,z)
    p.Color = c
    p.Anchored = true
    p.CastShadow = false
    p.Material = Enum.Material.SmoothPlastic
    p.Parent = workspace
    return p
end
for x=-40,40 do
    panel(x, -1, 0, 1, 2, 70, if x%2 == 0 then Color3.fromRGB(160,175,190) else Color3.fromRGB(50,60,75))
end
for i=-1,1 do
    local p = panel(14*i, 3, 0, 12, .3, 13, Color3.fromRGB(99,154,222))
    p.Material = Enum.Material.Glass
    p.Transparency = .45
    p.CFrame *= CFrame.Angles(0,0,math.rad(i*20))
    panel(14*i-2, 3, -1, .75, 6, .75, Color3.fromRGB(205,82,49))
end
