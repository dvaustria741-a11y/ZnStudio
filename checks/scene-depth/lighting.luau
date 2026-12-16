-- Soft at midnight. All dimensions are studs. Each column uses the same
-- light, and each bottom-row blocker bisects that column's cone.
local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 55
camera.CFrame = CFrame.lookAt(Vector3.new(0,80,0), Vector3.zero, -Vector3.zAxis)
local lighting = game.Lighting
lighting.ClockTime = 0
lighting.Brightness = 0
lighting.GlobalShadows = true
lighting.FogStart = 500
lighting.FogEnd = 1000
lighting.EnvironmentDiffuseScale = 0
lighting.EnvironmentSpecularScale = 0
lighting.Ambient = Color3.fromRGB(8,9,14)
lighting.OutdoorAmbient = lighting.Ambient
local function block(size,position)
    local p=Instance.new("Part")
    p.Size=size
    p.Anchored=true
    p.Color=Color3.fromRGB(190,190,190)
    p.Material=Enum.Material.SmoothPlastic
    p.Position=position
    p.Parent=workspace
    return p
end
block(Vector3.new(200,2,100),Vector3.new(0,-1,0))
for i,angle in ipairs({30,60,90,120}) do
    local x=(i-2.5)*40
    for _,z in ipairs({-20,20}) do
        local source=block(Vector3.one, Vector3.new(x,12,z))
        source.Transparency=1
        local l=Instance.new("SpotLight")
        l.Face=Enum.NormalId.Bottom
        l.Angle=angle
        l.Range=28
        l.Brightness=2
        l.Shadows=z>0
        l.Parent=source
        if z>0 then
            block(Vector3.new(2,10,32),Vector3.new(x+4,5,z))
        end
    end
end
