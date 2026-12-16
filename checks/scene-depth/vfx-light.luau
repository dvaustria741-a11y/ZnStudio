-- Studio Play at 1736 x 852. Unlit sparkles above, local-light strips below.
local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 45
camera.CFrame = CFrame.lookAt(Vector3.new(0,40,0),Vector3.zero,-Vector3.zAxis)
local l=game.Lighting
l.Brightness=0
l.Ambient=Color3.new()
l.OutdoorAmbient=Color3.new()
l.EnvironmentDiffuseScale=0
l.EnvironmentSpecularScale=0
local floor = Instance.new("Part")
floor.Anchored=true
floor.Size=Vector3.new(120,1,100)
floor.Position=Vector3.new(0,-20,0)
floor.Color=Color3.new()
floor.Parent=workspace
local function at(x,y,z)
    local a=Instance.new("Attachment")
    a.Position=Vector3.new(x,y+20,z)
    a.Parent=floor
    return a
end
for col, size in ipairs({.04,.08,.16,.32,.64,1.28,2.56}) do
    for row=1,8 do
        local p=Instance.new("ParticleEmitter")
        p.Enabled=false
        p.Size=NumberSequence.new(size)
        p.LightInfluence=0
        p.Lifetime=NumberRange.new(15)
        p.Speed=NumberRange.new(0)
        p.Parent=at((col-4)*8,0,-3-row*1.35)
        p:Emit(1)
    end
end
local lamp = Instance.new("PointLight")
lamp.Range=12
lamp.Brightness=1
lamp.Color=Color3.new(1,.5,.25)
lamp.Parent=at(0,4,7)
local function ribbon(kind, a,b)
    local f=Instance.new(kind)
    f.Attachment0, f.Attachment1=a,b
    f.LightInfluence=1
    f.LightEmission=0
    f.FaceCamera=true
    f.Transparency=NumberSequence.new(0)
    if kind=='Beam' then
        f.Width0,f.Width1=2,2
        f.Segments=80
    else
        f.Lifetime=15
        f.MinLength=.05
    end
    f.Parent=floor
end
ribbon("Beam", at(-23,0,4),at(23,0,4))
local a,b=at(-23,0,9),at(-23,0,11)
ribbon("Trail",a,b)
local elapsed=0
game:GetService("RunService").RenderStepped:Connect(function(dt)
    elapsed=math.min(elapsed+dt,1)
    a.Position=Vector3.new(-23+46*elapsed,20,9)
    b.Position=Vector3.new(-23+46*elapsed,20,11)
end)
