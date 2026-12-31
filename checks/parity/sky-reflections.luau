-- Measures how far away sky reflections fade out. Run it on the client in Play.
-- It builds 60 black parts at 30 depths, all the same size on screen, so any
-- brightness is reflection. The lower half has Reflectance 0.01.
-- Set the two values below and pin the quality level before each capture.
local PRIORITIZE, SCALE = false, 1

local DEPTHS = { 10, 15, 20, 25, 30, 35, 40, 45, 50, 60, 70, 80, 100, 120, 150, 180, 220, 270, 330, 400, 480, 560, 650, 750, 850, 950, 1050, 1120, 1180, 1300 }
local Lighting = game:GetService("Lighting")
local cam = workspace.CurrentCamera
local origin = Vector3.new(4000, 900, 4000)

local grid = Instance.new("Model")
grid.Name = "SkyReflections"
for row = 0, 1 do
    for i, d in DEPTHS do
        local col, line = (i - 1) % 10, (i - 1) // 10
        local p = Instance.new("Part")
        p.Anchored = true
        p.CastShadow = false
        p.Material = Enum.Material.SmoothPlastic
        p.Color = Color3.new()
        p.Reflectance = row * 0.01
        p.Size = Vector3.new(0.2, 0.13, 0.02) * d
        p.Position = origin + Vector3.new((col - 4.5) * 0.32, 0.5 - 0.2 * (line + 3 * row), -1.01) * d
        p.Parent = grid
    end
end
grid.Parent = workspace

Lighting.ClockTime = 12
Lighting.GeographicLatitude = 0
Lighting.LightingStyle = Enum.LightingStyle.Soft
Lighting.PrioritizeLightingQuality = PRIORITIZE
Lighting.EnvironmentSpecularScale = SCALE
game:GetService("RunService").RenderStepped:Connect(function()
    cam.CameraType = Enum.CameraType.Scriptable
    cam.FieldOfView = 70
    cam.CFrame = CFrame.new(origin)
end)
