-- Studio MCP Luau physics oracle probe (Edit DataModel via workspace:StepPhysics(1/240, parts)):
-- Captures deterministic numerical trajectories for P1..P10 and cleans up all temporary instances.

local lines = {}
local function log(s)
	lines[#lines + 1] = tostring(s)
end

local function fmtN(x)
	if type(x) ~= "number" then
		return tostring(x)
	end
	if x ~= x then
		return "nan"
	end
	if x == math.huge then
		return "inf"
	end
	if x == -math.huge then
		return "-inf"
	end
	if math.abs(x) < 1e-7 then
		x = 0
	end
	return string.format("%.6g", x)
end

local function fmtV3(v)
	if typeof(v) ~= "Vector3" then
		return tostring(v)
	end
	return string.format("(%s,%s,%s)", fmtN(v.X), fmtN(v.Y), fmtN(v.Z))
end

local function safeGet(obj, prop)
	local ok, val = pcall(function()
		return obj[prop]
	end)
	if ok then
		if typeof(val) == "Vector3" then
			return fmtV3(val)
		elseif type(val) == "number" then
			return fmtN(val)
		end
		return tostring(val)
	end
	return "ERR(" .. tostring(val) .. ")"
end

local function safeSet(obj, prop, val)
	local ok, err = pcall(function()
		obj[prop] = val
	end)
	return ok, err
end

local function fmtState(t, part, extra)
	local cf = part.CFrame
	local x, y, z, r00, r01, r02, r10, r11, r12 = cf:GetComponents()
	local v = part.AssemblyLinearVelocity
	local w = part.AssemblyAngularVelocity
	local s = string.format(
		"  t=%2d pos=(%s,%s,%s) r0=(%s,%s,%s) r1=(%s,%s,%s) v=(%s,%s,%s) w=(%s,%s,%s)",
		t,
		fmtN(x), fmtN(y), fmtN(z),
		fmtN(r00), fmtN(r01), fmtN(r02),
		fmtN(r10), fmtN(r11), fmtN(r12),
		fmtN(v.X), fmtN(v.Y), fmtN(v.Z),
		fmtN(w.X), fmtN(w.Y), fmtN(w.Z)
	)
	if extra and extra ~= "" then
		s = s .. " " .. extra
	end
	return s
end

local function makePart(name, size, cf, anchored, parent)
	local p = Instance.new("Part")
	p.Name = name
	p.Size = size
	p.Anchored = anchored
	p.CanCollide = false
	p.TopSurface = Enum.SurfaceType.Smooth
	p.BottomSurface = Enum.SurfaceType.Smooth
	p.FrontSurface = Enum.SurfaceType.Smooth
	p.BackSurface = Enum.SurfaceType.Smooth
	p.LeftSurface = Enum.SurfaceType.Smooth
	p.RightSurface = Enum.SurfaceType.Smooth
	p.CFrame = cf
	p.Parent = parent
	return p
end

local SAMPLE_60 = { [0] = true, [1] = true, [2] = true, [5] = true, [10] = true, [20] = true, [40] = true, [60] = true }
local SAMPLE_30 = { [0] = true, [1] = true, [2] = true, [5] = true, [10] = true, [20] = true, [30] = true }
local SAMPLE_20 = { [0] = true, [1] = true, [2] = true, [5] = true, [10] = true, [20] = true }
local SAMPLE_10 = { [0] = true, [1] = true, [2] = true, [5] = true, [10] = true }

local DT = 1 / 240

-- Clean leftover temp folder & pin gravity deterministically
local oldWs = workspace:FindFirstChild("_JointProbePhysics")
if oldWs then
	oldWs:Destroy()
end
local savedGravity = workspace.Gravity
workspace.Gravity = 196.2

local root = Instance.new("Folder")
root.Name = "_JointProbePhysics"
root.Parent = workspace

-- ============================================================================
-- P1: RocketPropulsion (CartoonFactor 0.7 / 0.0 / 1.0, ReachedTarget, Abort)
-- ============================================================================
local function runP1()
	log("=== P1: ROCKETPROPULSION ===")
	for idx, cfVal in ipairs({ 0.7, 0.0, 1.0 }) do
		local f = Instance.new("Folder")
		f.Name = "P1_" .. tostring(cfVal)
		f.Parent = root

		local ship = makePart("Ship", Vector3.new(2, 2, 4), CFrame.new(0, 100, 0), false, f)
		local beacon = makePart("Beacon", Vector3.new(2, 2, 2), CFrame.new(20, 105, 10), true, f)
		local rp = Instance.new("RocketPropulsion")
		if idx == 1 then
			log(string.format(
				"  Defaults: CartoonFactor=%s MaxSpeed=%s MaxThrust=%s MaxTorque=%s ThrustP=%s ThrustD=%s TurnP=%s TurnD=%s TargetRadius=%s TargetOffset=%s",
				safeGet(rp, "CartoonFactor"), safeGet(rp, "MaxSpeed"), safeGet(rp, "MaxThrust"),
				safeGet(rp, "MaxTorque"), safeGet(rp, "ThrustP"), safeGet(rp, "ThrustD"),
				safeGet(rp, "TurnP"), safeGet(rp, "TurnD"), safeGet(rp, "TargetRadius"),
				safeGet(rp, "TargetOffset")
			))
		end
		rp.Target = beacon
		rp.TargetOffset = Vector3.new(0, 2, 0)
		rp.CartoonFactor = cfVal
		rp.Parent = ship

		local reached = 0
		local conn = rp.ReachedTarget:Connect(function()
			reached += 1
		end)

		log(string.format("-- P1 CartoonFactor=%s mass=%s", fmtN(cfVal), fmtN(ship:GetMass())))
		rp:Fire()
		log(fmtState(0, ship))
		for t = 1, 20 do
			workspace:StepPhysics(DT, { ship }) task.wait()
			if SAMPLE_60[t] then
				log(fmtState(t, ship, "reached=" .. tostring(reached)))
			end
		end
		task.wait()
		log("  postWait reached=" .. tostring(reached))
		conn:Disconnect()
		f:Destroy()
	end

	-- P1 ReachedTarget test (close target)
	do
		local f = Instance.new("Folder")
		f.Name = "P1_Reach"
		f.Parent = root
		local ship = makePart("Ship", Vector3.new(2, 2, 4), CFrame.new(0, 100, 0), false, f)
		local beacon = makePart("Beacon", Vector3.new(2, 2, 2), CFrame.new(0, 100, -6), true, f)
		local rp = Instance.new("RocketPropulsion")
		rp.Target = beacon
		rp.TargetOffset = Vector3.new(0, 0, 0)
		rp.TargetRadius = 4
		rp.Parent = ship

		local reachedCount = 0
		local reachedAt = -1
		local curTick = 0
		local conn = rp.ReachedTarget:Connect(function()
			reachedCount += 1
			if reachedAt < 0 then
				reachedAt = curTick
			end
		end)

		log("-- P1_ReachedTarget (Beacon at 0,100,-6 TargetRadius=4)")
		rp:Fire()
		log(fmtState(0, ship))
		for t = 1, 20 do
			curTick = t
			workspace:StepPhysics(DT, { ship }) task.wait()
			if t % 5 == 0 then
				task.wait()
			end
			if t == 1 or t == 5 or t == 10 or t == 20 or t == 30 or t == 40 then
				log(fmtState(t, ship, string.format("reached=%d reachedAt=%d", reachedCount, reachedAt)))
			end
		end
		task.wait()
		log(string.format("  final reachedCount=%d reachedAt=%d", reachedCount, reachedAt))
		conn:Disconnect()
		f:Destroy()
	end

	-- P1 Abort() test
	do
		local f = Instance.new("Folder")
		f.Name = "P1_Abort"
		f.Parent = root
		local ship = makePart("Ship", Vector3.new(2, 2, 4), CFrame.new(0, 100, 0), false, f)
		local beacon = makePart("Beacon", Vector3.new(2, 2, 2), CFrame.new(20, 105, 10), true, f)
		local rp = Instance.new("RocketPropulsion")
		rp.Target = beacon
		rp.TargetOffset = Vector3.new(0, 2, 0)
		rp.Parent = ship

		log("-- P1_Abort (Fire 10 ticks, Abort, step 10 more ticks)")
		rp:Fire()
		log(fmtState(0, ship))
		for t = 1, 20 do
			if t == 11 then
				rp:Abort()
			end
			workspace:StepPhysics(DT, { ship }) task.wait()
			if t == 1 or t == 5 or t == 10 or t == 11 or t == 15 or t == 20 then
				log(fmtState(t, ship, t >= 11 and "ABORTED" or "FIRING"))
			end
		end
		f:Destroy()
	end
end

-- ============================================================================
-- P2: AlignOrientation PrimaryAxisLookAt
-- ============================================================================
local function runP2()
	log("=== P2: ALIGNORIENTATION PRIMARYAXISLOOKAT ===")
	local function runCase(label, ticks, sampleMap, setupFn)
		local f = Instance.new("Folder")
		f.Name = "P2_" .. label
		f.Parent = root

		local p = makePart("P", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), false, f)
		local a0 = Instance.new("Attachment")
		a0.Name = "A0"
		a0.Parent = p

		local ao = Instance.new("AlignOrientation")
		ao.Attachment0 = a0
		local okAlign, errAlign = safeSet(ao, "AlignType", Enum.AlignType.PrimaryAxisLookAt)
		setupFn(f, p, a0, ao)
		ao.Parent = p

		log(string.format("-- P2 %s mass=%s active=%s setAlignOk=%s%s",
			label, fmtN(p:GetMass()), safeGet(ao, "Active"), tostring(okAlign),
			okAlign and "" or (" err=" .. tostring(errAlign))
		))
		log(fmtState(0, p))
		for t = 1, ticks do
			workspace:StepPhysics(DT, { p }) task.wait()
			if sampleMap[t] then
				log(fmtState(t, p))
			end
		end
		f:Destroy()
	end

	runCase("2a_OneAtt_Servo", 60, SAMPLE_60, function(_, _, _, ao)
		ao.Mode = Enum.OrientationAlignmentMode.OneAttachment
		ao.RigidityEnabled = false
		ao.MaxTorque = 1e4
		ao.Responsiveness = 20
		ao.LookAtPosition = Vector3.new(10, 105, 0)
	end)

	runCase("2b_OneAtt_Rigid", 60, SAMPLE_60, function(_, _, _, ao)
		ao.Mode = Enum.OrientationAlignmentMode.OneAttachment
		ao.RigidityEnabled = true
		ao.LookAtPosition = Vector3.new(10, 105, 0)
	end)

	runCase("2c_OneAtt_AntiParallel_Servo", 60, SAMPLE_60, function(_, _, _, ao)
		ao.Mode = Enum.OrientationAlignmentMode.OneAttachment
		ao.RigidityEnabled = false
		ao.MaxTorque = 1e4
		ao.Responsiveness = 20
		ao.LookAtPosition = Vector3.new(-10, 100, 0)
	end)

	runCase("2c_OneAtt_AntiParallel_Rigid", 10, SAMPLE_10, function(_, _, _, ao)
		ao.Mode = Enum.OrientationAlignmentMode.OneAttachment
		ao.RigidityEnabled = true
		ao.LookAtPosition = Vector3.new(-10, 100, 0)
	end)

	runCase("2d_TwoAtt_Servo", 60, SAMPLE_60, function(f, _, _, ao)
		local target = makePart("Target", Vector3.new(2, 2, 2), CFrame.new(10, 105, 5), true, f)
		local a1 = Instance.new("Attachment")
		a1.Name = "A1"
		a1.Parent = target
		ao.Mode = Enum.OrientationAlignmentMode.TwoAttachment
		ao.Attachment1 = a1
		ao.RigidityEnabled = false
		ao.MaxTorque = 1e4
		ao.Responsiveness = 20
	end)
end

-- ============================================================================
-- P3: AnimationConstraint (IsKinematic=false default/custom vs IsKinematic=true)
-- ============================================================================
local function runP3()
	log("=== P3: ANIMATIONCONSTRAINT ===")
	local function runCase(label, setupFn, printDefaults)
		local f = Instance.new("Folder")
		f.Name = "P3_" .. label
		f.Parent = root

		local A = makePart("A", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), true, f)
		local B = makePart("B", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), false, f)
		local a0 = Instance.new("Attachment")
		a0.Name = "A0"
		a0.Parent = A
		local a1 = Instance.new("Attachment")
		a1.Name = "A1"
		a1.Parent = B

		local okNew, ac = pcall(Instance.new, "AnimationConstraint")
		if not okNew or not ac then
			log(string.format("-- P3 %s CREATE_ERR=%s", label, tostring(ac)))
			f:Destroy()
			return
		end

		if printDefaults then
			local defProps = {
				"IsKinematic", "LinearStrength", "LinearDamping", "MaxForce",
				"AngularStrength", "AngularDamping", "MaxTorque",
			}
			local parts = {}
			for _, prop in ipairs(defProps) do
				parts[#parts + 1] = prop .. "=" .. safeGet(ac, prop)
			end
			log("  Defaults: " .. table.concat(parts, " "))
		end

		ac.Attachment0 = a0
		ac.Attachment1 = a1
		ac.Transform = CFrame.new(2, 1, 0) * CFrame.Angles(0, 0.5, 0)
		local setLog = setupFn(ac) or ""
		ac.Parent = A

		log(string.format("-- P3 %s mass=%s active=%s%s", label, fmtN(B:GetMass()), safeGet(ac, "Active"), setLog))
		log(fmtState(0, B))
		for t = 1, 20 do
			workspace:StepPhysics(DT, { A, B }) task.wait()
			if SAMPLE_60[t] then
				log(fmtState(t, B))
			end
		end
		f:Destroy()
	end

	runCase("3a_NonKin_Default", function(ac)
		safeSet(ac, "IsKinematic", false)
		return ""
	end, true)

	runCase("3b_NonKin_Custom", function(ac)
		local errs = {}
		local cfg = {
			{ "IsKinematic", false },
			{ "LinearStrength", 5 },
			{ "LinearDamping", 0.5 },
			{ "MaxForce", 500 },
			{ "AngularStrength", 5 },
			{ "AngularDamping", 0.5 },
			{ "MaxTorque", 500 },
		}
		for _, kv in ipairs(cfg) do
			local ok, err = safeSet(ac, kv[1], kv[2])
			if not ok then
				errs[#errs + 1] = kv[1] .. ":ERR(" .. tostring(err) .. ")"
			end
		end
		if #errs > 0 then
			return " setErrs=[" .. table.concat(errs, "; ") .. "]"
		end
		return ""
	end, false)

	runCase("3c_Kinematic", function(ac)
		safeSet(ac, "IsKinematic", true)
		return ""
	end, false)
end

-- ============================================================================
-- P4: LinearVelocity Line mode (World / Attachment0 / Attachment1)
-- ============================================================================
local function runP4()
	log("=== P4: LINEARVELOCITY LINE MODE ===")
	local modes = {
		{ label = "4a_World", rel = Enum.ActuatorRelativeTo.World, useA1 = false },
		{ label = "4b_Attachment0", rel = Enum.ActuatorRelativeTo.Attachment0, useA1 = false },
		{ label = "4c_Attachment1", rel = Enum.ActuatorRelativeTo.Attachment1, useA1 = true },
	}
	for _, m in ipairs(modes) do
		local f = Instance.new("Folder")
		f.Name = "P4_" .. m.label
		f.Parent = root

		local p = makePart("P", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0) * CFrame.Angles(0, math.pi / 2, 0), false, f)
		local a0 = Instance.new("Attachment")
		a0.Name = "A0"
		a0.CFrame = CFrame.Angles(0, 0, math.pi / 4)
		a0.Parent = p

		local lv = Instance.new("LinearVelocity")
		lv.Attachment0 = a0
		lv.VelocityConstraintMode = Enum.VelocityConstraintMode.Line
		lv.LineDirection = Vector3.new(0, 1, 0)
		lv.LineVelocity = 10
		lv.MaxForce = 1e4
		lv.RelativeTo = m.rel

		if m.useA1 then
			local B = makePart("B", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0) * CFrame.Angles(math.pi / 4, 0, 0), true, f)
			local a1 = Instance.new("Attachment")
			a1.Name = "A1"
			a1.CFrame = CFrame.Angles(0, math.pi / 6, 0)
			a1.Parent = B
			lv.Attachment1 = a1
		end

		lv.Parent = p
		log(string.format("-- P4 %s mass=%s active=%s", m.label, fmtN(p:GetMass()), safeGet(lv, "Active")))
		log(fmtState(0, p))
		for t = 1, 20 do
			workspace:StepPhysics(DT, { p }) task.wait()
			if SAMPLE_60[t] then
				log(fmtState(t, p))
			end
		end
		f:Destroy()
	end
end

-- ============================================================================
-- P5: Legacy Rotate, RotateV, RotateP, VelocityMotor
-- ============================================================================
local function runP5()
	log("=== P5: LEGACY ROTATE / ROTATEV / ROTATEP / VELOCITYMOTOR ===")
	local function runJoint(label, cls, setupFn)
		local f = Instance.new("Folder")
		f.Name = "P5_" .. label
		f.Parent = root

		local A = makePart("A", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), true, f)
		local B = makePart("B", Vector3.new(2, 2, 2), CFrame.new(4, 100, 0), false, f)

		local okNew, j = pcall(Instance.new, cls)
		if not okNew or not j then
			log(string.format("-- P5 %s CREATE_ERR=%s", label, tostring(j)))
			f:Destroy()
			return
		end
		j.Part0 = A
		j.Part1 = B
		j.C0 = CFrame.new(2, 0, 0)
		j.C1 = CFrame.new(-2, 0, 0)
		local info = setupFn and setupFn(A, B, j) or ""
		j.Parent = A

		log(string.format("-- P5 %s mass=%s active=%s%s", label, fmtN(B:GetMass()), safeGet(j, "Active"), info))
		local function extra()
			local okCA, ca = pcall(function() return j.CurrentAngle end)
			return okCA and ("curAngle=" .. fmtN(ca)) or ""
		end
		log(fmtState(0, B, extra()))
		for t = 1, 20 do
			workspace:StepPhysics(DT, { A, B }) task.wait()
			if SAMPLE_60[t] then
				log(fmtState(t, B, extra()))
			end
		end
		f:Destroy()
	end

	runJoint("5a_Rotate_FreeSwing", "Rotate", nil)

	runJoint("5b_RotateV_Manual", "RotateV", function(A, _, j)
		A.RightSurface = Enum.SurfaceType.Motor
		A.RightSurfaceInput = Enum.InputType.Constant
		A.RightParamA = 0
		A.RightParamB = 2
		local okPB = safeSet(j, "ParamB", 2)
		local okSI = safeSet(j, "SurfaceInput", Enum.InputType.Constant)
		return string.format(" j.ParamB_ok=%s j.SurfaceInput_ok=%s", tostring(okPB), tostring(okSI))
	end)

	-- Surface-created RotateV via MakeJoints (verifies TopSurface=Motor + TopSurfaceInput=Constant + TopParamB=2)
	do
		local f = Instance.new("Folder")
		f.Name = "P5_5b_RotateV_Surface"
		f.Parent = root
		local A = makePart("A", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), true, f)
		A.CanCollide = true
		A.TopSurface = Enum.SurfaceType.Motor
		A.TopSurfaceInput = Enum.InputType.Constant
		A.TopParamA = 0
		A.TopParamB = 2
		local B = makePart("B", Vector3.new(4, 2, 2), CFrame.new(0, 102, 0), false, f)
		B.CanCollide = true
		pcall(function() B:MakeJoints() end)
		local rv = A:FindFirstChildOfClass("RotateV") or B:FindFirstChildOfClass("RotateV")
		log(string.format("-- P5 5b_RotateV_Surface mass=%s found=%s active=%s",
			fmtN(B:GetMass()), rv and rv.ClassName or "nil", rv and safeGet(rv, "Active") or "nil"
		))
		log(fmtState(0, B))
		for t = 1, 20 do
			workspace:StepPhysics(DT, { A, B }) task.wait()
			if SAMPLE_60[t] then
				log(fmtState(t, B))
			end
		end
		f:Destroy()
	end

	runJoint("5c_RotateP_BaseAngle", "RotateP", function(A, _, j)
		local okBA, errBA = safeSet(j, "BaseAngle", 1.0)
		A.RightSurface = Enum.SurfaceType.SteppingMotor
		A.RightSurfaceInput = Enum.InputType.Constant
		A.RightParamA = 0
		A.RightParamB = 1
		return string.format(" BaseAngle_ok=%s%s", tostring(okBA), okBA and "" or (" err=" .. tostring(errBA)))
	end)

	runJoint("5d_VelocityMotor", "VelocityMotor", function(_, _, j)
		local okDA = safeSet(j, "DesiredAngle", 1.5)
		local okMV = safeSet(j, "MaxVelocity", 0.1)
		return string.format(" DesiredAngle_ok=%s MaxVelocity_ok=%s", tostring(okDA), tostring(okMV))
	end)
end

-- ============================================================================
-- P6: Motor & Motor6D DesiredAngle + MaxVelocity + Transform
-- ============================================================================
local function runP6()
	log("=== P6: MOTOR & MOTOR6D DESIREDANGLE / MAXVELOCITY / TRANSFORM ===")
	local function runMotor(label, cls, desiredAngle, maxVel, transformCF)
		local f = Instance.new("Folder")
		f.Name = "P6_" .. label
		f.Parent = root

		local A = makePart("A", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), true, f)
		local B = makePart("B", Vector3.new(2, 2, 2), CFrame.new(4, 100, 0), false, f)

		local m = Instance.new(cls)
		m.Part0 = A
		m.Part1 = B
		m.C0 = CFrame.new(2, 0, 0)
		m.C1 = CFrame.new(-2, 0, 0)
		m.DesiredAngle = desiredAngle
		m.MaxVelocity = maxVel
		if transformCF then
			m.Transform = transformCF
		end
		m.Parent = A

		log(string.format("-- P6 %s active=%s", label, safeGet(m, "Active")))
		local function extra()
			local s = "curAngle=" .. fmtN(m.CurrentAngle)
			if cls == "Motor6D" then
				s = s .. " tfPos=" .. fmtV3(m.Transform.Position)
			end
			return s
		end
		log(fmtState(0, B, extra()))
		for t = 1, 20 do
			workspace:StepPhysics(DT, { A, B }) task.wait()
			if SAMPLE_20[t] then
				log(fmtState(t, B, extra()))
			end
		end
		f:Destroy()
	end

	runMotor("6a_Motor", "Motor", 1.57, 0.1, nil)
	runMotor("6b_Motor6D", "Motor6D", 1.57, 0.1, nil)
	runMotor("6c_Motor6D_WithTransform", "Motor6D", 1.0, 0.1, CFrame.new(0, 2, 0))
end

-- ============================================================================
-- P7: Glue & ManualGlue fracture test under 1e7 N VectorForce
-- ============================================================================
local function runP7()
	log("=== P7: GLUE & MANUALGLUE FRACTURE TEST (1e7 N) ===")
	for _, cls in ipairs({ "Glue", "ManualGlue" }) do
		local f = Instance.new("Folder")
		f.Name = "P7_" .. cls
		f.Parent = root

		local A = makePart("A", Vector3.new(4, 4, 4), CFrame.new(0, 100, 0), true, f)
		local B = makePart("B", Vector3.new(4, 4, 4), CFrame.new(0, 104, 0), false, f)

		local j = Instance.new(cls)
		j.Part0 = A
		j.Part1 = B
		j.C0 = CFrame.new(0, 2, 0)
		j.C1 = CFrame.new(0, -2, 0)
		j.F0 = Vector3.new(1, 0, 0)
		j.F1 = Vector3.new(0, 1, 0)
		j.F2 = Vector3.new(0, 0, 1)
		j.F3 = Vector3.new(-1, 0, 0)
		j.Parent = A

		local a0 = Instance.new("Attachment")
		a0.Parent = B
		local vf = Instance.new("VectorForce")
		vf.Attachment0 = a0
		vf.RelativeTo = Enum.ActuatorRelativeTo.World
		vf.Force = Vector3.new(0, 1e7, 0)
		vf.Parent = B

		log(string.format("-- P7 %s mass=%s", cls, fmtN(B:GetMass())))
		local function extra()
			return string.format("surv=%s act=%s", tostring(j.Parent ~= nil), safeGet(j, "Active"))
		end
		log(fmtState(0, B, extra()))
		for t = 1, 20 do
			workspace:StepPhysics(DT, { A, B }) task.wait()
			if SAMPLE_20[t] then
				log(fmtState(t, B, extra()))
			end
		end
		f:Destroy()
	end
end

-- ============================================================================
-- P8: Legacy Plane vs PlaneConstraint
-- ============================================================================
local function runP8()
	log("=== P8: PLANE VS PLANECONSTRAINT ===")
	local trajectories = {}
	for _, cls in ipairs({ "Plane", "PlaneConstraint" }) do
		local f = Instance.new("Folder")
		f.Name = "P8_" .. cls
		f.Parent = root

		local A = makePart("A", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0) * CFrame.Angles(0, 0, 0.3), true, f)
		local B = makePart("B", Vector3.new(2, 2, 2), CFrame.new(2, 103, 1), false, f)
		local a0 = Instance.new("Attachment")
		a0.Parent = A
		local a1 = Instance.new("Attachment")
		a1.Parent = B

		local okNew, c = pcall(Instance.new, cls)
		if not okNew or not c then
			log(string.format("-- P8 %s CREATE_ERR=%s", cls, tostring(c)))
			f:Destroy()
		else
			c.Attachment0 = a0
			c.Attachment1 = a1
			c.Parent = A

			log(string.format("-- P8 %s mass=%s active=%s", cls, fmtN(B:GetMass()), safeGet(c, "Active")))
			local traj = {}
			local function capture(t)
				local x, y, z, r00, r01, r02, r10, r11, r12 = B.CFrame:GetComponents()
				traj[t] = {
					pos = Vector3.new(x, y, z),
					rot = { r00, r01, r02, r10, r11, r12 },
					vel = B.AssemblyLinearVelocity,
					ang = B.AssemblyAngularVelocity,
				}
			end
			capture(0)
			log(fmtState(0, B))
			for t = 1, 20 do
				workspace:StepPhysics(DT, { A, B }) task.wait()
				capture(t)
				if SAMPLE_20[t] then
					log(fmtState(t, B))
				end
			end
			trajectories[cls] = traj
			f:Destroy()
		end
	end

	if trajectories["Plane"] and trajectories["PlaneConstraint"] then
		local maxPos, maxRot, maxVel, maxAng = 0, 0, 0, 0
		for t = 0, 20 do
			local a = trajectories["Plane"][t]
			local b = trajectories["PlaneConstraint"][t]
			maxPos = math.max(maxPos, (a.pos - b.pos).Magnitude)
			maxVel = math.max(maxVel, (a.vel - b.vel).Magnitude)
			maxAng = math.max(maxAng, (a.ang - b.ang).Magnitude)
			for i = 1, 6 do
				maxRot = math.max(maxRot, math.abs(a.rot[i] - b.rot[i]))
			end
		end
		log(string.format(
			"  Diff(Plane vs PlaneConstraint): maxPos=%g maxRot=%g maxVel=%g maxAng=%g",
			maxPos, maxRot, maxVel, maxAng
		))
	end
end

-- ============================================================================
-- P9: SpringConstraint anchored-to-dynamic
-- ============================================================================
local function runP9()
	log("=== P9: SPRINGCONSTRAINT ANCHORED-TO-DYNAMIC ===")
	local f = Instance.new("Folder")
	f.Name = "P9"
	f.Parent = root

	local A = makePart("A", Vector3.new(2, 2, 2), CFrame.new(0, 110, 0), true, f)
	local B = makePart("B", Vector3.new(2, 2, 2), CFrame.new(0, 104, 0), false, f)
	local a0 = Instance.new("Attachment")
	a0.Parent = A
	local a1 = Instance.new("Attachment")
	a1.Parent = B

	local s = Instance.new("SpringConstraint")
	s.Attachment0 = a0
	s.Attachment1 = a1
	s.FreeLength = 4
	s.Stiffness = 200
	s.Damping = 5
	s.Parent = A

	log(string.format("-- P9 SpringConstraint mass=%s active=%s", fmtN(B:GetMass()), safeGet(s, "Active")))
	log(fmtState(0, B, "curLen=" .. safeGet(s, "CurrentLength")))
	for t = 1, 20 do
		workspace:StepPhysics(DT, { A, B }) task.wait()
		if SAMPLE_30[t] then
			log(fmtState(t, B, "curLen=" .. safeGet(s, "CurrentLength")))
		end
	end
	f:Destroy()
end

-- ============================================================================
-- P10: BodyPosition:GetLastForce() & BodyVelocity:GetLastForce()
-- ============================================================================
local function runP10()
	log("=== P10: BODYPOSITION & BODYVELOCITY GETLASTFORCE ===")

	-- 10a: BodyPosition
	do
		local f = Instance.new("Folder")
		f.Name = "P10a"
		f.Parent = root
		local p = makePart("P", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), false, f)
		local bp = Instance.new("BodyPosition")
		bp.Position = Vector3.new(10, 105, 0)
		bp.MaxForce = Vector3.new(1e5, 1e5, 1e5)
		bp.P = 10000
		bp.D = 500
		bp.Parent = p

		local function lf()
			local ok, val = pcall(function() return bp:GetLastForce() end)
			return ok and ("lastForce=" .. fmtV3(val)) or ("lastForce=ERR(" .. tostring(val) .. ")")
		end

		log(string.format("-- P10a BodyPosition mass=%s", fmtN(p:GetMass())))
		log(fmtState(0, p, lf()))
		for t = 1, 10 do
			workspace:StepPhysics(DT, { p }) task.wait()
			if SAMPLE_10[t] then
				log(fmtState(t, p, lf()))
			end
		end
		f:Destroy()
	end

	-- 10b: BodyVelocity
	do
		local f = Instance.new("Folder")
		f.Name = "P10b"
		f.Parent = root
		local p = makePart("P", Vector3.new(2, 2, 2), CFrame.new(0, 100, 0), false, f)
		local bv = Instance.new("BodyVelocity")
		bv.Velocity = Vector3.new(10, 5, 0)
		bv.MaxForce = Vector3.new(1e5, 1e5, 1e5)
		bv.P = 1250
		bv.Parent = p

		local function lf()
			local ok, val = pcall(function() return bv:GetLastForce() end)
			return ok and ("lastForce=" .. fmtV3(val)) or ("lastForce=ERR(" .. tostring(val) .. ")")
		end

		log(string.format("-- P10b BodyVelocity mass=%s", fmtN(p:GetMass())))
		log(fmtState(0, p, lf()))
		for t = 1, 10 do
			workspace:StepPhysics(DT, { p }) task.wait()
			if SAMPLE_10[t] then
				log(fmtState(t, p, lf()))
			end
		end
		f:Destroy()
	end
end

-- Execute all physics probes with pcall isolation and guaranteed cleanup
log("ROBLOX_VERSION=" .. tostring(version()) .. " GRAVITY=" .. fmtN(workspace.Gravity) .. " DT=" .. fmtN(DT))
local probes = {
	{ "P1", runP1 },
	{ "P2", runP2 },
	{ "P3", runP3 },
	{ "P4", runP4 },
	{ "P5", runP5 },
	{ "P6", runP6 },
	{ "P7", runP7 },
	{ "P8", runP8 },
	{ "P9", runP9 },
	{ "P10", runP10 },
}

for _, pr in ipairs(probes) do
	local ok, err = pcall(pr[2])
	if not ok then
		log("PROBE_ERROR " .. pr[1] .. ": " .. tostring(err))
	end
end

pcall(function() root:Destroy() end)
pcall(function() workspace.Gravity = savedGravity end)

return table.concat(lines, "\n")
