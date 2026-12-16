local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 1
camera.CFrame = CFrame.lookAt(Vector3.zero,Vector3.yAxis,Vector3.zAxis)
local clouds = Instance.new("Clouds")
clouds.Enabled = mode ~= "clouds-off" and mode ~= "distance"
clouds.Cover = 1
clouds.Density = .15
clouds.Color = Color3.new(1,1,1)
clouds.Parent = workspace.Terrain
local lighting = game:GetService("Lighting")
lighting.Ambient = Color3.new(1,1,1)
lighting.OutdoorAmbient = Color3.new(1,1,1)
lighting.ClockTime = 15
lighting.FogStart = 1500000
lighting.FogEnd = 2000000
local distances = {18000,900000,1100000,1250000}
local spacing = .004
if mode == "distance" then
    distances = {96000,97500,98500,99000,99500,99800,99970,100030,100200,100500,101000,103000}
    spacing = .002
end
for i,y in ipairs(distances) do
    local part = Instance.new("Part")
    part.Anchored = true
    part.CastShadow = false
    part.Size = Vector3.new(y*.0015,5,y*.0015)
    part.Color = Color3.fromRGB(190,10,10)
    part.CFrame = CFrame.new((i-(#distances+1)/2)*spacing*y,y,0)
    part.Parent = workspace
end
print("cloud scene ready")
