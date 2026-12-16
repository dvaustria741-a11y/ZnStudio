-- Studio MCP Luau oracle probe (Edit DataModel):
-- Joints, Constraints, Attachments/Bones, SurfaceType Matrix, Rigid-Joint Mutations, Assembly Graph & Root Priority.
-- Self-contained and cleans up all temporary instances before returning.

local ReplicatedStorage = game:GetService("ReplicatedStorage")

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
	if math.abs(x) < 1e-6 then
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

local function fmtCF(cf)
	if typeof(cf) ~= "CFrame" then
		return tostring(cf)
	end
	local x, y, z, r00, r01, r02, r10, r11, r12, r20, r21, r22 = cf:GetComponents()
	return string.format(
		"pos(%s,%s,%s) r0(%s,%s,%s) r1(%s,%s,%s) r2(%s,%s,%s)",
		fmtN(x), fmtN(y), fmtN(z),
		fmtN(r00), fmtN(r01), fmtN(r02),
		fmtN(r10), fmtN(r11), fmtN(r12),
		fmtN(r20), fmtN(r21), fmtN(r22)
	)
end

local function fmtAny(v)
	local t = typeof(v)
	if t == "Vector3" then
		return fmtV3(v)
	elseif t == "CFrame" then
		return fmtCF(v)
	elseif t == "number" then
		return fmtN(v)
	elseif t == "Instance" then
		return v.ClassName .. ":" .. v.Name
	elseif t == "table" then
		local parts = {}
		for i, item in ipairs(v) do
			parts[i] = fmtAny(item)
		end
		return "[" .. table.concat(parts, ",") .. "]"
	end
	return tostring(v)
end

local function safeGet(obj, prop)
	local ok, val = pcall(function()
		return obj[prop]
	end)
	if ok then
		return fmtAny(val)
	end
	return "ERR(" .. tostring(val) .. ")"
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

local function listContains(tbl, target)
	for _, v in ipairs(tbl) do
		if v == target then
			return true
		end
	end
	return false
end

-- Clean any leftover folders from an interrupted run
local oldWs = workspace:FindFirstChild("_JointProbeDOM")
if oldWs then
	oldWs:Destroy()
end
local oldRs = ReplicatedStorage:FindFirstChild("_JointProbeDOM_RS")
if oldRs then
	oldRs:Destroy()
end

local root = Instance.new("Folder")
root.Name = "_JointProbeDOM"
root.Parent = workspace

local rsRoot = Instance.new("Folder")
rsRoot.Name = "_JointProbeDOM_RS"
rsRoot.Parent = ReplicatedStorage

-- ============================================================================
-- SECTION 1: Attachments & Bones
-- ============================================================================
local function runSection1()
	log("=== SECTION 1: ATTACHMENTS & BONES ===")
	local f = Instance.new("Folder")
	f.Name = "Sec1"
	f.Parent = root

	local P = makePart("P", Vector3.new(4, 4, 4), CFrame.new(10, 20, 30) * CFrame.Angles(0, math.pi / 2, 0), true, f)

	local A1 = Instance.new("Attachment")
	A1.Name = "A1"
	A1.CFrame = CFrame.new(1, 2, 3) * CFrame.Angles(0, 0, math.pi / 2)
	A1.Parent = P

	local A2 = Instance.new("Attachment")
	A2.Name = "A2"
	A2.CFrame = CFrame.new(0, 4, 0)
	A2.Parent = A1

	local B1 = Instance.new("Bone")
	B1.Name = "B1"
	B1.CFrame = CFrame.new(0, 1, 0)
	B1.Transform = CFrame.new(0, 0, 5) * CFrame.Angles(math.pi / 2, 0, 0)
	B1.Parent = P

	local B2 = Instance.new("Bone")
	B2.Name = "B2"
	B2.CFrame = CFrame.new(0, 2, 0)
	B2.Transform = CFrame.new(3, 0, 0)
	B2.Parent = B1

	local A3 = Instance.new("Attachment")
	A3.Name = "A3"
	A3.CFrame = CFrame.new(0, 0, 1)
	A3.Parent = B2

	local nodes = { A1, A2, B1, B2, A3 }
	local commonProps = {
		"WorldCFrame",
		"WorldPosition",
		"WorldAxis",
		"WorldSecondaryAxis",
		"Position",
		"Axis",
		"SecondaryAxis",
		"Rotation",
		"WorldRotation",
		"Orientation",
		"WorldOrientation",
	}

	for _, node in ipairs(nodes) do
		log(string.format("-- Node %s (%s, parent=%s)", node.Name, node.ClassName, node.Parent.Name))
		for _, prop in ipairs(commonProps) do
			log(string.format("  %s.%s = %s", node.Name, prop, safeGet(node, prop)))
		end
		if node:IsA("Bone") then
			log(string.format("  %s.TransformedCFrame = %s", node.Name, safeGet(node, "TransformedCFrame")))
			log(string.format("  %s.TransformedWorldCFrame = %s", node.Name, safeGet(node, "TransformedWorldCFrame")))
		end
	end

	-- Methods on Attachment and Bone
	log("-- Methods on Attachment vs Bone")
	local mA = Instance.new("Attachment")
	mA.Name = "MethodAtt"
	mA.CFrame = CFrame.new(1, 0, 0)
	mA.Parent = P

	local mB = Instance.new("Bone")
	mB.Name = "MethodBone"
	mB.CFrame = CFrame.new(0, 1, 0)
	mB.Parent = P

	local mRod = Instance.new("RodConstraint")
	mRod.Name = "MethodRod"
	mRod.Attachment0 = mA
	mRod.Attachment1 = mB
	mRod.Parent = P

	for _, target in ipairs({ mA, mB }) do
		local tag = target.ClassName .. "(" .. target.Name .. ")"
		local okGC, resGC = pcall(function()
			return target:GetConstraints()
		end)
		log(string.format("  %s:GetConstraints() ok=%s res=%s", tag, tostring(okGC), fmtAny(resGC)))

		local okGA, resGA = pcall(function()
			return target:GetAxis()
		end)
		log(string.format("  %s:GetAxis() ok=%s res=%s", tag, tostring(okGA), fmtAny(resGA)))

		local okGSA, resGSA = pcall(function()
			return target:GetSecondaryAxis()
		end)
		log(string.format("  %s:GetSecondaryAxis() ok=%s res=%s", tag, tostring(okGSA), fmtAny(resGSA)))

		local okSA, resSA = pcall(function()
			target:SetAxis(Vector3.new(0, 1, 0))
		end)
		log(string.format(
			"  %s:SetAxis(0,1,0) ok=%s err=%s -> Axis=%s SecondaryAxis=%s",
			tag, tostring(okSA), okSA and "nil" or tostring(resSA), safeGet(target, "Axis"), safeGet(target, "SecondaryAxis")
		))

		local okSSA, resSSA = pcall(function()
			target:SetSecondaryAxis(Vector3.new(0, 0, 1))
		end)
		log(string.format(
			"  %s:SetSecondaryAxis(0,0,1) ok=%s err=%s -> Axis=%s SecondaryAxis=%s",
			tag, tostring(okSSA), okSSA and "nil" or tostring(resSSA), safeGet(target, "Axis"), safeGet(target, "SecondaryAxis")
		))
	end
	mRod:Destroy()
	mA:Destroy()
	mB:Destroy()

	-- .Changed listener on a fresh Attachment
	log("-- Attachment.Changed listener")
	log("  Workspace.SignalBehavior = " .. safeGet(workspace, "SignalBehavior"))
	local chAtt = Instance.new("Attachment")
	chAtt.Name = "ChangedAtt"
	chAtt.Parent = P
	task.wait()

	local fired = {}
	local conn = chAtt.Changed:Connect(function(prop)
		fired[#fired + 1] = prop
	end)

	local changedTests = {
		{ "CFrame", function() chAtt.CFrame = CFrame.new(1, 2, 3) * CFrame.Angles(0.3, 0.4, 0.5) end },
		{ "Position", function() chAtt.Position = Vector3.new(4, 5, 6) end },
		{ "Orientation", function() chAtt.Orientation = Vector3.new(10, 20, 30) end },
		{ "WorldCFrame", function() chAtt.WorldCFrame = CFrame.new(15, 25, 35) * CFrame.Angles(0.1, 0.2, 0.3) end },
		{ "WorldPosition", function() chAtt.WorldPosition = Vector3.new(16, 26, 36) end },
		{ "WorldOrientation", function() chAtt.WorldOrientation = Vector3.new(15, 25, 35) end },
		{ "Axis", function() chAtt.Axis = Vector3.new(0, 1, 0) end },
		{ "SecondaryAxis", function() chAtt.SecondaryAxis = Vector3.new(0, 0, 1) end },
	}
	for _, t in ipairs(changedTests) do
		fired = {}
		local ok, err = pcall(t[2])
		task.wait()
		log(string.format(
			"  set %s: ok=%s err=%s fired=[%s]",
			t[1], tostring(ok), ok and "nil" or tostring(err), table.concat(fired, ", ")
		))
	end
	conn:Disconnect()
	chAtt:Destroy()

	-- Constraints attached to nested A2 (under Attachment) and A3 (under Bone->Bone)
	log("-- Constraints on nested A2 (under Attachment) and A3 (under Bone->Bone)")
	local constraintClasses = { "RodConstraint", "HingeConstraint", "RigidConstraint", "AnimationConstraint" }
	for _, anchorAtt in ipairs({ A2, A3 }) do
		for _, cls in ipairs(constraintClasses) do
			local Q = makePart("Q", Vector3.new(2, 2, 2), CFrame.new(10, 30, 30), false, f)
			local QA = Instance.new("Attachment")
			QA.Name = "QA"
			QA.Parent = Q

			local okNew, c = pcall(Instance.new, cls)
			if okNew and c then
				c.Name = cls .. "_" .. anchorAtt.Name
				pcall(function() c.Attachment0 = anchorAtt end)
				pcall(function() c.Attachment1 = QA end)
				c.Parent = P

				local extra = ""
				if cls == "RodConstraint" then
					extra = " CurrentDistance=" .. safeGet(c, "CurrentDistance")
				elseif cls == "HingeConstraint" then
					extra = " CurrentAngle=" .. safeGet(c, "CurrentAngle")
				elseif cls == "AnimationConstraint" then
					extra = " IsKinematic=" .. safeGet(c, "IsKinematic")
				end

				local pRoot = P.AssemblyRootPart and P.AssemblyRootPart.Name or "nil"
				local qRoot = Q.AssemblyRootPart and Q.AssemblyRootPart.Name or "nil"
				log(string.format(
					"  %s att0=%s att1=QA: Active=%s%s P.AssemblyRootPart=%s Q.AssemblyRootPart=%s",
					cls, anchorAtt.Name, safeGet(c, "Active"), extra, pRoot, qRoot
				))
				c:Destroy()
			else
				log(string.format("  %s att0=%s: CREATE_ERR=%s", cls, anchorAtt.Name, tostring(c)))
			end
			Q:Destroy()
		end
	end

	f:Destroy()
end

-- ============================================================================
-- SECTION 2: 10x10 SurfaceType Matrix & Model:BreakJoints()
-- ============================================================================
local function runSection2()
	log("=== SECTION 2: 10x10 SURFACETYPE MATRIX & BREAKJOINTS ===")
	local f = Instance.new("Folder")
	f.Name = "Sec2"
	f.Parent = root

	local surfaceTypes = {
		Enum.SurfaceType.Smooth,
		Enum.SurfaceType.Glue,
		Enum.SurfaceType.Weld,
		Enum.SurfaceType.Studs,
		Enum.SurfaceType.Inlet,
		Enum.SurfaceType.Universal,
		Enum.SurfaceType.Hinge,
		Enum.SurfaceType.Motor,
		Enum.SurfaceType.SteppingMotor,
		Enum.SurfaceType.SmoothNoOutlines,
	}

	local function collectJoints(container, A, B)
		local found = {}
		local seen = {}
		local function add(j)
			if j and j:IsA("JointInstance") and not seen[j] then
				seen[j] = true
				found[#found + 1] = j
			end
		end
		for _, d in ipairs(container:GetDescendants()) do
			if d:IsA("JointInstance") then
				add(d)
			end
		end
		for _, j in ipairs(A:GetJoints()) do
			add(j)
		end
		for _, j in ipairs(B:GetJoints()) do
			add(j)
		end
		table.sort(found, function(x, y)
			if x.ClassName ~= y.ClassName then
				return x.ClassName < y.ClassName
			end
			return x.Name < y.Name
		end)
		return found
	end

	local function describeJoints(joints)
		local parts = {}
		for _, j in ipairs(joints) do
			local p0 = j.Part0 and j.Part0.Name or "nil"
			local p1 = j.Part1 and j.Part1.Name or "nil"
			local par = j.Parent and j.Parent.Name or "nil"
			local desc = string.format(
				"%s(parent=%s P0=%s P1=%s C0=[%s] C1=[%s]",
				j.ClassName, par, p0, p1, fmtCF(j.C0), fmtCF(j.C1)
			)
			if j:IsA("Glue") then
				desc = desc .. string.format(
					" F0=%s F1=%s F2=%s F3=%s",
					fmtV3(j.F0), fmtV3(j.F1), fmtV3(j.F2), fmtV3(j.F3)
				)
			end
			desc = desc .. ")"
			parts[#parts + 1] = desc
		end
		return table.concat(parts, "; ")
	end

	local modes = {
		{
			name = "MakeJoints",
			invoke = function(B)
				B:MakeJoints()
			end,
		},
		{
			name = "JoinToOutsiders.Surface",
			invoke = function(B)
				workspace:JoinToOutsiders({ B }, Enum.JointCreationMode.Surface)
			end,
		},
		{
			name = "JoinToOutsiders.All",
			invoke = function(B)
				workspace:JoinToOutsiders({ B }, Enum.JointCreationMode.All)
			end,
		},
	}

	for _, mode in ipairs(modes) do
		log("-- Surface Matrix Mode: " .. mode.name)
		local createdRows = {}
		local emptyCount = 0
		local errCount = 0
		for _, sA in ipairs(surfaceTypes) do
			for _, sB in ipairs(surfaceTypes) do
				local pairFolder = Instance.new("Folder")
				pairFolder.Name = "Pair"
				pairFolder.Parent = f

				local A = makePart("A", Vector3.new(4, 4, 4), CFrame.new(0, 100, 0), true, pairFolder)
				A.CanCollide = true
				A.TopSurface = sA

				local B = makePart("B", Vector3.new(4, 4, 4), CFrame.new(0, 104, 0), false, pairFolder)
				B.CanCollide = true
				B.BottomSurface = sB

				local ok, err = pcall(mode.invoke, B)
				if not ok then
					errCount += 1
					createdRows[#createdRows + 1] = {
						pair = sA.Name .. "/" .. sB.Name,
						desc = "ERR(" .. tostring(err) .. ")",
					}
				else
					local joints = collectJoints(pairFolder, A, B)
					if #joints == 0 then
						emptyCount += 1
					else
						createdRows[#createdRows + 1] = {
							pair = sA.Name .. "/" .. sB.Name,
							desc = describeJoints(joints),
						}
					end
				end
				pairFolder:Destroy()
			end
		end

		log(string.format(
			"  Summary %s: created=%d empty=%d errors=%d",
			mode.name, #createdRows, emptyCount, errCount
		))
		if #createdRows <= 40 then
			for _, row in ipairs(createdRows) do
				log(string.format("  %s -> %s", row.pair, row.desc))
			end
		else
			local order = {}
			local groups = {}
			for _, row in ipairs(createdRows) do
				if not groups[row.desc] then
					groups[row.desc] = {}
					order[#order + 1] = row.desc
				end
				table.insert(groups[row.desc], row.pair)
			end
			for idx, desc in ipairs(order) do
				local pairsList = groups[desc]
				log(string.format("  Group%d (count=%d): %s", idx, #pairsList, desc))
				log("    pairs: " .. table.concat(pairsList, ", "))
			end
		end
	end

	-- Model:BreakJoints() test with unrelated Weld parented inside Model
	log("-- Model:BreakJoints() unrelated-weld survival test")
	local bjFolder = Instance.new("Folder")
	bjFolder.Name = "BreakJointsTest"
	bjFolder.Parent = f

	local M = Instance.new("Model")
	M.Name = "TestModel"
	M.Parent = bjFolder

	local X = makePart("X", Vector3.new(2, 2, 2), CFrame.new(0, 120, 0), false, M)
	local Y = makePart("Y", Vector3.new(2, 2, 2), CFrame.new(0, 122, 0), true, M)
	local Out1 = makePart("Out1", Vector3.new(2, 2, 2), CFrame.new(10, 120, 0), true, bjFolder)
	local Out2 = makePart("Out2", Vector3.new(2, 2, 2), CFrame.new(10, 122, 0), false, bjFolder)

	local wIn = Instance.new("Weld")
	wIn.Name = "W_InsideBoth"
	wIn.Part0 = X
	wIn.Part1 = Y
	wIn.Parent = X

	local wUnrelated = Instance.new("Weld")
	wUnrelated.Name = "W_UnrelatedInModel"
	wUnrelated.Part0 = Out1
	wUnrelated.Part1 = Out2
	wUnrelated.Parent = M

	local wCross = Instance.new("Weld")
	wCross.Name = "W_CrossParentedOutside"
	wCross.Part0 = X
	wCross.Part1 = Out1
	wCross.Parent = Out1

	M:BreakJoints()
	log(string.format(
		"  W_InsideBoth(P0=X,P1=Y,parent=X): survived=%s parent=%s",
		tostring(wIn.Parent ~= nil), wIn.Parent and wIn.Parent.Name or "nil"
	))
	log(string.format(
		"  W_UnrelatedInModel(P0=Out1,P1=Out2,parent=Model): survived=%s parent=%s",
		tostring(wUnrelated.Parent ~= nil), wUnrelated.Parent and wUnrelated.Parent.Name or "nil"
	))
	log(string.format(
		"  W_CrossParentedOutside(P0=X,P1=Out1,parent=Out1): survived=%s parent=%s",
		tostring(wCross.Parent ~= nil), wCross.Parent and wCross.Parent.Name or "nil"
	))

	bjFolder:Destroy()
	f:Destroy()
end

-- ============================================================================
-- SECTION 3: BasePart Position/Orientation/Rotation/CFrame/PivotTo on Rigid Joints
-- ============================================================================
local function runSection3()
	log("=== SECTION 3: RIGID JOINT MUTATIONS (Position/Orientation/Rotation/CFrame/PivotTo) ===")
	local f = Instance.new("Folder")
	f.Name = "Sec3"
	f.Parent = root

	local jointTypes = { "Weld", "Snap", "Glue", "Motor6D", "WeldConstraint", "RigidConstraint" }
	local ops = {
		{ "Position", function(B) B.Position = Vector3.new(10, 54, 0) end },
		{ "Orientation", function(B) B.Orientation = Vector3.new(0, 90, 0) end },
		{ "Rotation", function(B) B.Rotation = Vector3.new(0, 45, 0) end },
		{ "CFrame", function(B) B.CFrame = CFrame.new(10, 54, 0) end },
		{ "PivotTo", function(B) B:PivotTo(CFrame.new(10, 54, 0)) end },
	}

	for _, jt in ipairs(jointTypes) do
		for _, op in ipairs(ops) do
			local sub = Instance.new("Folder")
			sub.Name = jt .. "_" .. op[1]
			sub.Parent = f

			local A = makePart("A", Vector3.new(4, 4, 4), CFrame.new(0, 50, 0), true, sub)
			local B = makePart("B", Vector3.new(4, 4, 4), CFrame.new(0, 54, 0), false, sub)

			local j
			local okBuild, buildErr = pcall(function()
				j = Instance.new(jt)
				j.Name = "J"
				if jt == "RigidConstraint" then
					local a0 = Instance.new("Attachment")
					a0.Name = "A0"
					a0.CFrame = CFrame.new(0, 2, 0)
					a0.Parent = A
					local a1 = Instance.new("Attachment")
					a1.Name = "A1"
					a1.CFrame = CFrame.new(0, -2, 0)
					a1.Parent = B
					j.Attachment0 = a0
					j.Attachment1 = a1
				elseif jt == "WeldConstraint" then
					j.Part0 = A
					j.Part1 = B
				else
					j.Part0 = A
					j.Part1 = B
					j.C0 = CFrame.new(0, 2, 0)
					j.C1 = CFrame.new(0, -2, 0)
				end
				j.Parent = A
			end)

			if not okBuild or not j then
				log(string.format("  %s.%s BUILD_ERR=%s", jt, op[1], tostring(buildErr)))
			else
				pcall(function()
					workspace:StepPhysics(1 / 240, { A, B })
				end)
				local preActive = safeGet(j, "Active")

				local okOp, opErr = pcall(op[2], B)
				local immSurvived = (j.Parent ~= nil)
				local immEnabled = safeGet(j, "Enabled")
				local immActive = safeGet(j, "Active")
				local immA = fmtV3(A.Position)
				local immB = fmtV3(B.Position)
				local immBOri = fmtV3(B.Orientation)

				pcall(function()
					workspace:StepPhysics(1 / 240, { A, B })
					workspace:StepPhysics(1 / 240, { A, B })
				end)
				local postSurvived = (j.Parent ~= nil)
				local postActive = safeGet(j, "Active")
				local postA = fmtV3(A.Position)
				local postB = fmtV3(B.Position)
				local postBOri = fmtV3(B.Orientation)

				log(string.format(
					"  %-15s %-11s ok=%s preAct=%s | imm: surv=%s en=%s act=%s A=%s B=%s Bori=%s | +2ticks: surv=%s act=%s A=%s B=%s Bori=%s%s",
					jt, op[1], tostring(okOp), preActive,
					tostring(immSurvived), immEnabled, immActive, immA, immB, immBOri,
					tostring(postSurvived), postActive, postA, postB, postBOri,
					okOp and "" or (" ERR=" .. tostring(opErr))
				))
			end
			sub:Destroy()
		end
	end

	f:Destroy()
end

-- ============================================================================
-- SECTION 4: Assembly Graph, Root Priority & Active Matrix
-- ============================================================================
local function runSection4()
	log("=== SECTION 4: ASSEMBLY GRAPH, ROOT PRIORITY & ACTIVE MATRIX ===")
	local f = Instance.new("Folder")
	f.Name = "Sec4"
	f.Parent = root

	local specs = {
		{ name = "Weld", cls = "Weld", kind = "joint" },
		{ name = "ManualWeld", cls = "ManualWeld", kind = "joint" },
		{ name = "Snap", cls = "Snap", kind = "joint" },
		{ name = "Glue", cls = "Glue", kind = "joint" },
		{ name = "ManualGlue", cls = "ManualGlue", kind = "joint" },
		{ name = "WeldConstraint", cls = "WeldConstraint", kind = "partpair" },
		{ name = "RigidConstraint", cls = "RigidConstraint", kind = "att2" },
		{ name = "Motor", cls = "Motor", kind = "joint" },
		{ name = "Motor6D", cls = "Motor6D", kind = "joint" },
		{ name = "AnimationConstraint(Kin=T)", cls = "AnimationConstraint", kind = "att2", setup = function(c) c.IsKinematic = true end },
		{ name = "AnimationConstraint(Kin=F)", cls = "AnimationConstraint", kind = "att2", setup = function(c) c.IsKinematic = false end },
		{ name = "Rotate", cls = "Rotate", kind = "joint" },
		{ name = "RotateV", cls = "RotateV", kind = "joint" },
		{ name = "RotateP", cls = "RotateP", kind = "joint" },
		{ name = "VelocityMotor", cls = "VelocityMotor", kind = "joint" },
		{ name = "HingeConstraint", cls = "HingeConstraint", kind = "att2" },
		{ name = "BallSocketConstraint", cls = "BallSocketConstraint", kind = "att2" },
		{ name = "PrismaticConstraint", cls = "PrismaticConstraint", kind = "att2" },
		{ name = "CylindricalConstraint", cls = "CylindricalConstraint", kind = "att2" },
		{ name = "UniversalConstraint", cls = "UniversalConstraint", kind = "att2" },
		{ name = "PlaneConstraint", cls = "PlaneConstraint", kind = "att2" },
		{ name = "Plane", cls = "Plane", kind = "att2" },
		{ name = "RodConstraint", cls = "RodConstraint", kind = "att2" },
		{ name = "RopeConstraint", cls = "RopeConstraint", kind = "att2" },
		{ name = "SpringConstraint", cls = "SpringConstraint", kind = "att2" },
		{ name = "TorsionSpringConstraint", cls = "TorsionSpringConstraint", kind = "att2" },
		{ name = "AlignPosition", cls = "AlignPosition", kind = "att2" },
		{ name = "AlignOrientation", cls = "AlignOrientation", kind = "att2" },
		{ name = "LinearVelocity", cls = "LinearVelocity", kind = "att1" },
		{ name = "AngularVelocity", cls = "AngularVelocity", kind = "att1" },
		{ name = "VectorForce", cls = "VectorForce", kind = "att1" },
		{ name = "Torque", cls = "Torque", kind = "att1" },
		{ name = "LineForce", cls = "LineForce", kind = "att2" },
		{ name = "NoCollisionConstraint", cls = "NoCollisionConstraint", kind = "partpair" },
	}

	local function buildPair(spec, anchA, anchB, enabled, jointInRS, part1InRS)
		local sub = Instance.new("Folder")
		sub.Name = "Case"
		sub.Parent = f

		local A = makePart("A", Vector3.new(4, 4, 4), CFrame.new(0, 200, 0), anchA, sub)
		local B = makePart("B", Vector3.new(2, 2, 2), CFrame.new(0, 204, 0), anchB, part1InRS and rsRoot or sub)

		local okNew, j = pcall(Instance.new, spec.cls)
		if not okNew or not j then
			sub:Destroy()
			B:Destroy()
			return nil, nil, nil, nil, "CREATE_ERR:" .. tostring(j)
		end
		j.Name = "J"

		if spec.kind == "joint" or spec.kind == "partpair" then
			j.Part0 = A
			j.Part1 = B
		elseif spec.kind == "att2" then
			local a0 = Instance.new("Attachment")
			a0.Name = "A0"
			a0.Parent = A
			local a1 = Instance.new("Attachment")
			a1.Name = "A1"
			a1.Parent = B
			j.Attachment0 = a0
			j.Attachment1 = a1
		elseif spec.kind == "att1" then
			local a0 = Instance.new("Attachment")
			a0.Name = "A0"
			a0.Parent = A
			local a1 = Instance.new("Attachment")
			a1.Name = "A1"
			a1.Parent = B
			j.Attachment0 = a0
			pcall(function() j.Attachment1 = a1 end)
		end

		if spec.setup then
			pcall(spec.setup, j)
		end
		if enabled == false then
			pcall(function() j.Enabled = false end)
		end
		j.Parent = jointInRS and rsRoot or A
		return sub, A, B, j, nil
	end

	local function cleanupCase(sub, B, j)
		if j then pcall(function() j:Destroy() end) end
		if B then pcall(function() B:Destroy() end) end
		if sub then pcall(function() sub:Destroy() end) end
	end

	log("-- Main Active & Graph Matrix (A=4x4x4, B=2x2x2)")
	log("  Columns: class | act(au,aa,uu,dis,jRS,p1RS) | conn(F,T) inJoints | au_BRoot au_AMass | uu_BRoot uu_AMass")
	for _, spec in ipairs(specs) do
		local function probeActive(anchA, anchB, enabled, jointInRS, part1InRS)
			local sub, A, B, j, err = buildPair(spec, anchA, anchB, enabled, jointInRS, part1InRS)
			if err then
				return err
			end
			local act = safeGet(j, "Active")
			cleanupCase(sub, B, j)
			return act
		end

		local subAU, A_au, B_au, j_au, errAU = buildPair(spec, true, false, true, false, false)
		if errAU then
			log(string.format("  %-26s | %s", spec.name, errAU))
		else
			local actAU = safeGet(j_au, "Active")
			local connF = listContains(A_au:GetConnectedParts(false), B_au)
			local connT = listContains(A_au:GetConnectedParts(true), B_au)
			local inJoints = listContains(A_au:GetJoints(), j_au)
			local auBRoot = B_au.AssemblyRootPart and B_au.AssemblyRootPart.Name or "nil"
			local auAMass = fmtN(A_au.AssemblyMass)
			cleanupCase(subAU, B_au, j_au)

			local actAA = probeActive(true, true, true, false, false)

			local subUU, A_uu, B_uu, j_uu = buildPair(spec, false, false, true, false, false)
			local actUU = safeGet(j_uu, "Active")
			local uuBRoot = B_uu.AssemblyRootPart and B_uu.AssemblyRootPart.Name or "nil"
			local uuAMass = fmtN(A_uu.AssemblyMass)
			cleanupCase(subUU, B_uu, j_uu)

			local actDis = probeActive(true, false, false, false, false)
			local actJRS = probeActive(true, false, true, true, false)
			local actP1RS = probeActive(true, false, true, false, true)

			log(string.format(
				"  %-26s | au=%-5s aa=%-5s uu=%-5s dis=%-5s jRS=%-5s p1RS=%-5s | connF=%-5s connT=%-5s inJ=%-5s | auRoot=%-3s auMass=%-7s | uuRoot=%-3s uuMass=%-7s",
				spec.name, actAU, actAA, actUU, actDis, actJRS, actP1RS,
				tostring(connF), tostring(connT), tostring(inJoints),
				auBRoot, auAMass, uuBRoot, uuAMass
			))
		end
	end

	-- OneAttachment mode tests for AlignPosition, AlignOrientation, LinearVelocity, AngularVelocity, VectorForce, Torque
	log("-- OneAttachment Mode Active Matrix (Attachment0 on single Part P)")
	local oneAttSpecs = {
		{
			name = "AlignPosition(1Att)",
			cls = "AlignPosition",
			setup = function(c) c.Mode = Enum.PositionAlignmentMode.OneAttachment end,
		},
		{
			name = "AlignOrientation(1Att)",
			cls = "AlignOrientation",
			setup = function(c) c.Mode = Enum.OrientationAlignmentMode.OneAttachment end,
		},
		{ name = "LinearVelocity(1Att)", cls = "LinearVelocity" },
		{ name = "AngularVelocity(1Att)", cls = "AngularVelocity" },
		{ name = "VectorForce(1Att)", cls = "VectorForce" },
		{ name = "Torque(1Att)", cls = "Torque" },
	}
	for _, spec in ipairs(oneAttSpecs) do
		local function testOne(anchored, enabled, cInRS, pInRS)
			local sub = Instance.new("Folder")
			sub.Name = "OneCase"
			sub.Parent = f
			local P = makePart("P", Vector3.new(2, 2, 2), CFrame.new(0, 210, 0), anchored, pInRS and rsRoot or sub)
			local a0 = Instance.new("Attachment")
			a0.Name = "A0"
			a0.Parent = P
			local c = Instance.new(spec.cls)
			c.Attachment0 = a0
			if spec.setup then
				pcall(spec.setup, c)
			end
			if not enabled then
				pcall(function() c.Enabled = false end)
			end
			c.Parent = cInRS and rsRoot or P
			local act = safeGet(c, "Active")
			c:Destroy()
			P:Destroy()
			sub:Destroy()
			return act
		end
		log(string.format(
			"  %-24s | unanch=%-5s anch=%-5s dis=%-5s cRS=%-5s pRS=%-5s",
			spec.name,
			testOne(false, true, false, false),
			testOne(true, true, false, false),
			testOne(false, false, false, false),
			testOne(false, true, true, false),
			testOne(false, true, false, true)
		))
	end

	-- Assembly Root Tie-Breaker Tests
	log("-- Assembly Root Tie-Breaker Tests")
	local function runTieTest(label, buildFn)
		local sub = Instance.new("Folder")
		sub.Name = "Tie"
		sub.Parent = f
		local ok, p1, p2 = pcall(buildFn, sub)
		if not ok then
			log(string.format("  %s ERR=%s", label, tostring(p1)))
		else
			local r1 = p1.AssemblyRootPart and p1.AssemblyRootPart.Name or "nil"
			local r2 = p2.AssemblyRootPart and p2.AssemblyRootPart.Name or "nil"
			log(string.format(
				"  %-56s -> P1(%s).Root=%-16s P2(%s).Root=%-16s Mass1=%-8s Mass2=%-8s",
				label, p1.Name, r1, p2.Name, r2, fmtN(p1.AssemblyMass), fmtN(p2.AssemblyMass)
			))
		end
		sub:Destroy()
	end

	local function weldParts(a, b, cls)
		local w = Instance.new(cls or "Weld")
		w.Part0 = a
		w.Part1 = b
		w.C0 = CFrame.new(0, 2, 0)
		w.Parent = a
		return w
	end

	runTieTest("1. Anchored small(1,1,1) vs Unanch huge(10,10,10)", function(sub)
		local p1 = makePart("AnchSmall", Vector3.new(1, 1, 1), CFrame.new(0, 230, 0), true, sub)
		local p2 = makePart("UnanchHuge", Vector3.new(10, 10, 10), CFrame.new(0, 240, 0), false, sub)
		weldParts(p1, p2)
		return p1, p2
	end)

	runTieTest("2. RootPriority=5 small(1) vs RP=0 huge(10)", function(sub)
		local p1 = makePart("RP5Small", Vector3.new(1, 1, 1), CFrame.new(0, 230, 0), false, sub)
		p1.RootPriority = 5
		local p2 = makePart("RP0Huge", Vector3.new(10, 10, 10), CFrame.new(0, 240, 0), false, sub)
		p2.RootPriority = 0
		weldParts(p1, p2)
		return p1, p2
	end)

	runTieTest("3. Massless=true huge(10) vs Massless=false small(1)", function(sub)
		local p1 = makePart("MasslessHuge", Vector3.new(10, 10, 10), CFrame.new(0, 230, 0), false, sub)
		p1.Massless = true
		local p2 = makePart("SolidSmall", Vector3.new(1, 1, 1), CFrame.new(0, 240, 0), false, sub)
		p2.Massless = false
		weldParts(p1, p2)
		return p1, p2
	end)

	runTieTest("4a. Massless=T+RP=10 huge(10) vs Massless=F+RP=0 small(1)", function(sub)
		local p1 = makePart("ML_RP10_Huge", Vector3.new(10, 10, 10), CFrame.new(0, 230, 0), false, sub)
		p1.Massless = true
		p1.RootPriority = 10
		local p2 = makePart("Solid_RP0_Small", Vector3.new(1, 1, 1), CFrame.new(0, 240, 0), false, sub)
		p2.Massless = false
		p2.RootPriority = 0
		weldParts(p1, p2)
		return p1, p2
	end)

	runTieTest("4b. Massless=T+RP=10 (4,4,4) vs Massless=F+RP=0 (4,4,4)", function(sub)
		local p1 = makePart("ML_RP10", Vector3.new(4, 4, 4), CFrame.new(0, 230, 0), false, sub)
		p1.Massless = true
		p1.RootPriority = 10
		local p2 = makePart("Solid_RP0", Vector3.new(4, 4, 4), CFrame.new(0, 240, 0), false, sub)
		p2.Massless = false
		p2.RootPriority = 0
		weldParts(p1, p2)
		return p1, p2
	end)

	runTieTest("5a. Humanoid Model: HRP(2,2,1) vs Torso(4,4,4) [Weld]", function(sub)
		local m = Instance.new("Model")
		m.Name = "HumModel"
		m.Parent = sub
		local hum = Instance.new("Humanoid")
		hum.Parent = m
		local hrp = makePart("HumanoidRootPart", Vector3.new(2, 2, 1), CFrame.new(0, 230, 0), false, m)
		local torso = makePart("Torso", Vector3.new(4, 4, 4), CFrame.new(0, 234, 0), false, m)
		weldParts(hrp, torso, "Weld")
		return hrp, torso
	end)

	runTieTest("5b. Humanoid Model: HRP(2,2,1) vs Torso(4,4,4) [Motor6D]", function(sub)
		local m = Instance.new("Model")
		m.Name = "HumModel2"
		m.Parent = sub
		local hum = Instance.new("Humanoid")
		hum.Parent = m
		local hrp = makePart("HumanoidRootPart", Vector3.new(2, 2, 1), CFrame.new(0, 230, 0), false, m)
		local torso = makePart("Torso", Vector3.new(4, 4, 4), CFrame.new(0, 234, 0), false, m)
		weldParts(hrp, torso, "Motor6D")
		return hrp, torso
	end)

	f:Destroy()
end

-- Run all sections with pcall isolation and guaranteed cleanup
log("ROBLOX_VERSION=" .. tostring(version()))
local sections = {
	{ "Section1", runSection1 },
	{ "Section2", runSection2 },
	{ "Section3", runSection3 },
	{ "Section4", runSection4 },
}

for _, sec in ipairs(sections) do
	local ok, err = pcall(sec[2])
	if not ok then
		log("SECTION_ERROR " .. sec[1] .. ": " .. tostring(err))
	end
end

pcall(function() root:Destroy() end)
pcall(function() rsRoot:Destroy() end)

return table.concat(lines, "\n")
