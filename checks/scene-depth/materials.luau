-- The lower row exercises both original and resized union projection.
local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 45
camera.CFrame = CFrame.lookAt(Vector3.new(0,0,30), Vector3.zero)
local l = game.Lighting
l.Brightness = 2
l.ClockTime = 14
l.Ambient = Color3.new(.5,.5,.5)
l.OutdoorAmbient = l.Ambient
l.EnvironmentDiffuseScale = 0
l.EnvironmentSpecularScale = 0
local function block(x, y, w, h, material)
    local p = Instance.new("Part")
    p.Anchored = true
    p.CastShadow = false
    p.Material = material
    p.Color = Color3.fromRGB(174,152,115)
    p.Size = Vector3.new(w,h,1)
    p.Position = Vector3.new(x,y,0)
    p.Parent = workspace
    return p
end
for i,material in ipairs({Enum.Material.Wood, Enum.Material.WoodPlanks, Enum.Material.Brick, Enum.Material.DiamondPlate}) do
    local x = (i-2.5)*11
    block(x,5,9,8,material)
    local a = block(x,-6,9,6,material)
    local b = block(x-1,-3,7,4,material)
    local u = a:UnionAsync({b})
    u.Anchored = true
    u.CastShadow = false
    u.UsePartColor = true
    if i%2 == 0 then u.Size *= Vector3.new(.8,1.15,1) end
    u.Parent = workspace
    a:Destroy()
    b:Destroy()
end
