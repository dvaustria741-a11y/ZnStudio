-- Neutral ambient light isolates contact shadows from cast shadows and sky reflections.
local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 45
camera.CFrame = CFrame.lookAt(Vector3.new(0, 15, 26), Vector3.new(0, 2, 0))
local light = game.Lighting
light.Brightness = 0
light.Ambient = Color3.new(.75,.75,.75)
light.OutdoorAmbient = light.Ambient
light.EnvironmentDiffuseScale = 0
light.EnvironmentSpecularScale = 0
light.FogStart = 99990
light.FogEnd = 100000
local function slab(x,y,z,w,h,d)
    local part = Instance.new("Part")
    part.Anchored = true
    part.CastShadow = false
    part.Size = Vector3.new(w,h,d)
    part.Material = Enum.Material.SmoothPlastic
    part.Color = Color3.fromRGB(185,185,185)
    part.CFrame = CFrame.new(x,y,z)
    part.Parent = workspace
end
slab(0,-1,0,100,2,90)
slab(0,10,-9,100,20,1)
for i, gap in ipairs({0, .15, .5, 1.5, 4}) do
    slab((i-3)*8, 2+gap, 0, 5, 4, 5)
end
slab(0,.5,7,20,1,1)
slab(-14,2,7,.25,4,1)
slab(14,2,7,.25,4,1)
