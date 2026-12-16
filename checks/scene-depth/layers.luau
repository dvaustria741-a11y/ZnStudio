-- Run on the client in an empty place. Coordinates are on the y=0 plane.
-- Left to right, each row is a control followed by back and front objects.
local camera = workspace.CurrentCamera
camera.CameraType = Enum.CameraType.Scriptable
camera.FieldOfView = 45
camera.CFrame = CFrame.lookAt(Vector3.new(0,40,0),Vector3.zero,-Vector3.zAxis)
local blue = Color3.new(.35,.1,1)
local red = Color3.new(1,.05,.05)
local function plate(x,y,z,w,d,color,a,material,tilt)
    local part = Instance.new("Part")
    part.Anchored = true
    part.CastShadow = false
    part.Size = Vector3.new(w,.2,d)
    part.Material = material
    part.Color = color
    part.Transparency = a
    part.CFrame = CFrame.new(x,y,z) * CFrame.Angles(0,0,math.rad(tilt or 0))
    part.Parent = workspace
end
local glass = Enum.Material.Glass
local plastic = Enum.Material.Plastic
plate(0,-13,0,100,100,Color3.new(.2,.2,.2),0,plastic)
-- Upper row, blue Glass, and lower row, water. The red plate is either
-- wholly behind or wholly in front of the refractive surface.
plate(0,0,-10,56,8,blue,.45,glass)
local t = workspace.Terrain
t.WaterWaveSize = 0
t.WaterWaveSpeed = 0
t.WaterColor = Color3.new(0,.15,.8)
t.WaterTransparency = .25
t:FillBlock(CFrame.new(0,-6,10),Vector3.new(56,12,8),Enum.Material.Water)
for _,z in ipairs({-10,10}) do
    for i,x in ipairs({-10,0,10,20}) do
        local y = if i%2 == 1 then -3 else 3
        local k = (40-y)/40
        plate(x*k,y,z*k,6,6,red,.25,if i<=2 then glass else plastic)
    end
end
-- Middle row. The back/front relation changes inside each tilted plate.
-- Rightmost test reverses creation order, without moving the intersection.
plate(-20,0,0,8,8,blue,.45,glass)
plate(-10,0,0,8,8,red,.25,glass)
for _,x in ipairs({0,10,20}) do
    if x ~= 20 then plate(x,0,0,8,8,blue,.45,glass) end
    plate(x,0,0,8,6,red,.25,if x==10 then plastic else glass,30)
    if x == 20 then plate(x,0,0,8,8,blue,.45,glass) end
end
