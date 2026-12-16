-- Left three effects are behind the surface, right three in front.
local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 45
camera.CFrame = CFrame.lookAt(Vector3.new(0,40,0),Vector3.zero,-Vector3.zAxis)
local function block(pos, size, color, transparency)
    local part = Instance.new("Part")
    part.Anchored = true
    part.CastShadow = false
    part.Size = size
    part.Color = color
    part.Transparency = transparency
    part.CFrame = CFrame.new(pos)
    part.Parent = workspace
    return part
end
block(Vector3.new(0,-13,0),Vector3.new(100,1,100),Color3.new(.2,.2,.2),0)
if surface == "water" or surface == "water-still" then
    local t = workspace.Terrain
    t.WaterWaveSize = 0
    if surface == "water-still" then t.WaterWaveSpeed = 0 end
    t.WaterColor = Color3.new(0,.15,.8)
    t.WaterTransparency = .25
    t:FillBlock(CFrame.new(0,-6,0),Vector3.new(48,12,24),Enum.Material.Water)
else
    local panel = block(Vector3.zero,Vector3.new(40,.2,18),Color3.new(0,.1,1),.25)
    if surface == "glass" then
        panel.Material = Enum.Material.Glass
        -- Studio refracts the opaque floor but clips the effects behind this surface.
        panel.Color = Color3.new(.35,.1,1)
        panel.Transparency = .45
    end
end

local root = block(Vector3.zero,Vector3.new(.1,.1,.1),Color3.new(),1)
local function point(x,y,z)
    local a = Instance.new("Attachment")
    a.Position = Vector3.new(x,y,z)
    a.Parent = root
    return a
end
local red = ColorSequence.new(Color3.new(1,.05,0))
local function strip(kind,a,b)
    local fx = Instance.new(kind)
    fx.Attachment0,fx.Attachment1 = a,b
    fx.Color = red
    fx.Transparency = NumberSequence.new(0)
    fx.LightInfluence = 0
    fx.FaceCamera = true
    if kind == "Beam" then
        fx.Width0,fx.Width1 = 2,2
        fx.Segments = 40
    else
        fx.Lifetime = 10
        fx.MinLength = .05
    end
    fx.Parent = root
end
for _,side in ipairs({-1,1}) do
    local y = 6*side
    local x = side*(40-y)/40
    strip("Beam",point(15*x,y,-14),point(15*x,y,14))
    local p = Instance.new("ParticleEmitter")
    p.Rate = 10
    p.Size = NumberSequence.new(4)
    p.Color = red
    p.LightInfluence = 0
    p.Speed = NumberRange.new(0)
    p.Parent = point(10*x,y,0)
    local a,b = point(5*x-1,y,-9),point(5*x+1,y,-9)
    strip("Trail",a,b)
    local time = 0
    game:GetService("RunService").RenderStepped:Connect(function(dt)
        time = math.min(time+dt,1)
        local z = 18*time-9
        a.Position = Vector3.new(5*x-1,y,z)
        b.Position = Vector3.new(5*x+1,y,z)
    end)
end
strip("Beam",point(0,-6,-10),point(0,6,10))
