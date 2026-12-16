#!/usr/bin/env python3
"""Generate src/studio_settings_schema.rs from Studio 0.747 settings.

Run python3 -I checks/studio-settings/gen_schema.py from the repository root.
Only settings used for defaults are included. Other rows use the dialog values.
"""
import json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
APP = os.path.dirname(os.path.dirname(HERE))
VALUES = json.load(open(os.path.join(HERE, 'defaults.json')))['values']
DUMP = json.load(open(os.path.join(APP, 'api-dump.json')))
ENUMS = {e['Name']: [(i['Name'], i['Value']) for i in e['Items']] for e in DUMP['Enums']}

# Settings items: (class, settings() child name, page title).
ITEMS = [
    ('Studio', 'Studio'),
    ('DebugSettings', 'Diagnostics'),
    ('NetworkSettings', 'Network'),
    ('PhysicsSettings', 'Physics'),
    ('RenderSettings', 'Rendering'),
]

# Kinds: b bool, i int, f float, e:Enum, c Color3, s string, font QFont,
# dir QDir, ro (read-only, live value).
# Row: (label, member, kind[, default as the dialog shows it])
S = 'Studio'
PAGES = [
    ('Studio', S, [
        ('Camera', [
            ('Camera Speed', 'Camera Speed', 'f'),
            ('Pan Speed', 'Camera Pan Speed', 'f', 1.0),
            ('Shift Speed', 'Camera Shift Speed', 'f'),
            ('Scroll Speed', 'Camera Mouse Wheel Speed', 'f'),
            ('Scroll Towards Cursor Position', 'Camera Zoom to Mouse Position', 'b'),
        ]),
        ('Directories', [
            ('Plugins Dir', 'PluginsDir', 'dir', 'Plugins'),
            ('Custom Icon Dir', 'IconOverrideDir', 'dir', 'CustomIconDirectory'),
            ('Instance Defaults Dir', 'DefaultInstancesDir', 'dir', 'DefaultInstances'),
            ('Reload plugins on file changed', 'ReloadLocalPluginsOnChange', 'b', False),
        ]),
        ('Script Sync', [
            ('Auto resume sync on place open', 'AutoResumeSyncOnPlaceOpen', 'b', True),
            ('Resume conflicted sync on place open', 'ActionOnAutoResumeSync', 'e:ActionOnAutoResumeSync', 'DontResume'),
            ('Keep local files/directories after sync', 'ActionOnStopSync', 'e:ActionOnStopSync'),
            ('File extension', 'DefaultScriptSyncFileType', 'e:DefaultScriptSyncFileType', 'Luau'),
            ('External script editor', 'ExternalEditorMode', 'e:ExternalEditorMode', 'SystemDefault'),
        ]),
        ('General', [
            ('Always Save Script Changes', 'Always Save Script Changes', 'b'),
            ('Language', 'DisplayLanguage', 'e:@Language', 'SystemDefault'),
            ('Theme', 'Theme', 'e:@StudioTheme', 'Default'),
        ]),
        ('Auto-Recovery', [
            ('Auto-Recovery Enabled', 'Auto-Recovery Enabled', 'b'),
            ('Auto-Recovery Interval (Minutes)', 'Auto-Recovery Interval (Minutes)', 'i'),
        ]),
        ('Output', [
            ('Output Layout Mode', 'Output Layout Mode', 'e:OutputLayoutMode'),
            ('Clear Output On Start', 'Clear Output On Start', 'b'),
            ('Output Font', 'Output Font', 'font', 10),
            ('Maximum Output Lines', 'Maximum Output Lines', 'i'),
        ]),
        ('Debugger', [
            ('Plugin Debugging Enabled', 'PluginDebuggingEnabled', 'b', False),
            ('Command bar operates on local state at breakpoint', 'CommandBarLocalState', 'b'),
            ('Script Timeout Length', 'ScriptTimeoutLength', 'i'),
        ]),
        ('Browsing', [
            ('Deprecated Objects Shown', 'DeprecatedObjectsShown', 'b'),
            ('Permission Level Shown', 'PermissionLevelShown', 'e:PermissionLevelShown'),
        ]),
        ('Advanced', [
            ('Show Diagnostics Bar', 'Show Diagnostics Bar', 'b'),
            ('Respect Studio shortcuts when game has focus', 'Respect Studio shortcuts when game has focus', 'b'),
            ('Set Pivot of Imported Parts', 'Set Pivot of Imported Parts', 'b'),
            ('Enable Client/Server MDI for Play Solo', 'Enable Client/Server MDI', 'b', True),
        ]),
        ('PrimaryPart', [
            ('Select/Hover Color', 'Select/Hover Color', 'c'),
            ('Line Thickness', 'Line Thickness', 'f'),
        ]),
        ('Audio', [
            ('Only Play Audio from Window in Focus', 'Only Play Audio from Window in Focus', 'b'),
            ('Main Volume', 'Main Volume', 'f', 1.0),
        ]),
        ('Undo', [
            ('Runtime Undo Behavior', 'RuntimeUndoBehavior', 'e:RuntimeUndoBehavior'),
        ]),
        ('Explorer', [
            ('Show plus button on hover in Explorer', 'Show plus button on hover in Explorer', 'b'),
            ('Show Hidden Objects in Explorer', 'Show Hidden Objects in Explorer', 'b'),
            ('Show Core GUI in Explorer while Playing', 'Show Core GUI in Explorer while Playing', 'b'),
            ('Show Plugin GUI Service in Explorer', 'Show Plugin GUI Service in Explorer', 'b'),
        ]),
        ('Visualization', [
            ('Show Navigation Mesh', 'Show Navigation Mesh', 'b'),
            ('Show Navigation Labels', 'Show Navigation Labels', 'b', False),
            ('Show Decomposition Geometry', '@PhysicsSettings.ShowDecompositionGeometry', 'b'),
            ('Show Light Guides', 'Show Light Guides', 'b', True),
            ('Show Pathfinding Links', 'Show Pathfinding Links', 'b', True),
        ]),
        ('Test', [
            ('Load All Built-In Plugins in Test Mode', 'LoadAllBuiltinPluginsInRunModes', 'b', False),
            ('Load User Plugins in Test Mode', 'LoadUserPluginsInRunModes', 'b', True),
        ]),
        ('Find Replace All', [
            ('Max Results', 'MaxFindReplaceAllResults', 'i', 20000),
            ('Find as you type', 'EnableFindOnType', 'b', True),
        ]),
        ('Updates', [
            ('Automatically background download updates', 'AutoUpdateEnabled', 'b', True),
        ]),
        ('Command Bar', [
            ('Font', 'CommandBarFont', 'font', 10),
            ('Execute Command with Return', 'CommandBarEnterExec', 'b', False),
            ('Command History Length', 'CommandBarHistoryLen', 'i', 50),
        ]),
    ]),
    ('Selection', S, [
        ('Dragger Behavior', [
            ('Move/Scale Max Soft Snaps', 'DraggerMaxSoftSnaps', 'i', 32),
            ('Soft Snap Margin Multiplier', 'DraggerSoftSnapMarginFactor', 'f', 1.0),
            ('Summon Snap Margin Multiplier', 'DraggerSummonMarginFactor', 'f', 1.0),
            ('Tilt/Rotate Animation Duration', 'DraggerTiltRotateDuration', 'f', 0.13),
            ('Physical Draggers Select Scope (Alt-click) By Default', 'Physical Draggers Select Scope By Default', 'b', True),
            ('Use Bounding Box Move Handles', 'Use Bounding Box Move Handles', 'b', False),
        ]),
        # Rustudio's 3D transform handles.
        ('Transform Gizmos', [
            ('Gizmo Size', 'GizmoSizePercent', 'i', 100),
            ('Gizmo Thickness', 'GizmoThicknessPercent', 'i', 100),
            ('Gizmo X Axis Color', 'GizmoXColor', 'c', (232, 76, 61)),
            ('Gizmo Y Axis Color', 'GizmoYColor', 'c', (98, 204, 92)),
            ('Gizmo Z Axis Color', 'GizmoZColor', 'c', (66, 136, 240)),
        ]),
        ('Dragger Visualization', [
            ('Show Snap Targets', 'DraggerShowTargetSnap', 'b', True),
            ('Show Hover Ruler', 'DraggerShowHoverRuler', 'b', True),
            ('Show Numeric Measurements', 'DraggerShowMeasurement', 'b', True),
            ('Show Dragged Point', 'DraggerShowDraggedPoint', 'b', True),
            ('Active Dragger Color', 'DraggerActiveColor', 'c', (255, 255, 0)),
            ('Passive Dragger Color', 'DraggerPassiveColor', 'c', (255, 255, 255)),
            ('Pivot Snap To Geometry Color', 'Pivot Snap To Geometry Color', 'c', (255, 0, 255)),
            ('Major Grid Line Every...', 'DraggerMajorGridIncrement', 'i', 5),
        ]),
        ('Selection Visualization', [
            ('Show Hover Over', 'Show Hover Over', 'b'),
            ('Animate Hover Over', 'Animate Hover Over', 'b'),
            ('Hover Animate Speed', 'Hover Animate Speed', 'e:HoverAnimateSpeed'),
            ('Selection Color', 'Select Color', 'c'),
            ('Hover Over Color', 'Hover Over Color', 'c'),
            ('Active Selection Color', 'Active Color', 'c'),
            ('Active Hover Over Color', 'Active Hover Over Color', 'c'),
            ('Selection Line Thickness', 'Selection Line Thickness', 'i', 2),
            ('Hover Line Thickness', 'Hover Line Thickness', 'i', 4),
            ('Selection Box Thickness', 'Selection Box Thickness', 'f', 1.0),
            ('Hover Box Thickness', 'Hover Box Thickness', 'f', 4.0),
        ]),
    ]),
    ('Script Editor', S, [
        ('General', [
            ('Font', 'Font', 'font', 10),
            ('Tab Width', 'Tab Width', 'i'),
            ('Indent Using Spaces', 'Indent Using Spaces', 'b'),
            ('Large File Line Count Threshold', 'LargeFileLineCountThreshold', 'i', 5000),
            ('Large File Character Threshold', 'LargeFileThreshold', 'i', 1000000),
            ('Text Wrapping', 'Text Wrapping', 'b'),
            ('Show Whitespace', 'Show Whitespace', 'b'),
            ('Scroll Past Last Line', 'Scroll Past Last Line', 'b'),
            ('Rulers (1, 2, ...)', 'Rulers', 's'),
            ('Format On Type', 'Format On Type', 'b'),
            ('Format On Paste', 'Format On Paste', 'b'),
            ('Auto Indent Rule', 'Auto Indent Rule', 'e:AutoIndentRule'),
            ('Auto Closing Brackets', 'Auto Closing Brackets', 'b'),
            ('Auto Closing Quotes', 'Auto Closing Quotes', 'b'),
            ('Auto Delete Closing Brackets and Quotes', 'Auto Delete Closing Brackets and Quotes', 'b'),
            ('Skip Closing Brackets and Quotes', 'Skip Closing Brackets and Quotes', 'b'),
            ('Auto Clean Empty Line', 'Auto Clean Empty Line', 'b'),
            ('Enable Autocomplete', 'Enable Autocomplete', 'b'),
            ('Highlight Current Line', 'Highlight Current Line', 'b'),
            ('Highlight Current Word', 'Highlight Occurances', 'b'),
            ('Enable Temporary Script Tabs', 'Enable Temporary Tabs', 'b'),
            ('Enable Temporary Script Tabs In Explorer', 'Enable Temporary Tabs In Explorer', 'b'),
            ('Autocomplete Plugin-security methods', 'ScriptEditorShouldShowPluginMethods', 'b', False),
            ('Enable On-Type Autocomplete', 'EnableOnTypeAutocomplete', 'b', True),
            ('Enable Script Analysis', 'Enable Script Analysis', 'b', True),
            ('Enable Type Hover', 'Enable Type Hover', 'b', True),
            ('Enable Signature Help', 'Enable Signature Help', 'b', True),
            ('Enable Signature Help Documentation', 'Enable Signature Help Doc View', 'b', True),
            ('Enable Autocomplete Documentation', 'Enable Autocomplete Doc View', 'b', True),
            ('Enable Scrollbar Markers', 'Enable Scrollbar Markers', 'b', True),
            ('Enable Indentation Rulers', 'EnableIndentationRulers', 'b', True),
            ('Autocomplete Acceptance Behavior', 'AutocompleteAcceptanceBehavior', 'e:CompletionAcceptanceBehavior', 'InsertOnEnterReplaceOnTab'),
            ('Enable Overtype Mode', 'EnableOvertypeMode', 'b', False),
        ]),
        ('Code Assist', [
            ('Enable Code-Assist', 'EnableCodeAssist', 'b', True),
            ('Auto-trigger', 'Automatically trigger AI Code Completion', 'b', True),
            ('Enable Assistant Selection Tooltips', 'EnableSelectionTooltips', 'b', True),
        ]),
        ('Theme', [
            ('Script Editor Color Preset', 'Script Editor Color Preset', 'e:StudioScriptEditorColorPresets'),
            ('Text Color', 'Text Color', 'c'),
            ('Background Color', 'Background Color', 'c'),
            ('Selection Color', 'Selection Color', 'c'),
            ('Selection Background Color', 'Selection Background Color', 'c'),
            ('Operator Color', 'Operator Color', 'c'),
            ('Number Color', 'Number Color', 'c'),
            ('String Color', 'String Color', 'c'),
            ('Comment Color', 'Comment Color', 'c'),
            ('Keyword Color', 'Keyword Color', 'c'),
            ('Error Color', 'Error Color', 'c'),
            ('Warning Color', 'Warning Color', 'c'),
            ('Information Color', 'InformationColor', 'c'),
            ('Hint Color', 'HintColor', 'c'),
            ('Find Selection Background Color', 'Find Selection Background Color', 'c'),
            ('Matching Word Background Color', 'Matching Word Background Color', 'c'),
            ('Built-in Function Color', 'Built-in Function Color', 'c'),
            ('Whitespace Color', 'Whitespace Color', 'c'),
            ('Current Line Highlight Color', 'Current Line Highlight Color', 'c'),
            ('Debugger Current Line Color', 'Debugger Current Line Color', 'c'),
            ('Debugger Error Line Color', 'Debugger Error Line Color', 'c'),
            ('Local Method Color', 'Method Color', 'c'),
            ('Local Property Color', 'Property Color', 'c'),
            ('"nil" Color', '"nil" Color', 'c'),
            ('Bool Color', 'Bool Color', 'c'),
            ('"function" Color', '"function" Color', 'c'),
            ('"local" Color', '"local" Color', 'c'),
            ('"self" Color', '"self" Color', 'c'),
            ('Luau Keyword Color', 'Luau Keyword Color', 'c'),
            ('Function Name Color', 'Function Name Color', 'c'),
            ('TODO Color', '"TODO" Color', 'c'),
            ('Script Ruler Color', 'Ruler Color', 'c'),
            ('Script Bracket Color', 'Bracket Color', 'c'),
            ('Type Color', 'TypeColor', 'c'),
            ('Documentation Code Block Background Color', 'Doc View Code Background Color', 'c', (53, 55, 65)),
            ('Menu Primary Text Color', 'Primary Text Color', 'c'),
            ('Menu Secondary Text Color', 'Secondary Text Color', 'c'),
            ('Menu Selected Text Color', 'Selected Text Color', 'c'),
            ('Menu Item Background', 'Menu Item Background Color', 'c'),
            ('Selected Menu Item Background', 'Selected Menu Item Background Color', 'c'),
            ('Script Editor Scrollbar Background', 'Script Editor Scrollbar Background Color', 'c'),
            ('Script Editor Scrollbar Handle', 'Script Editor Scrollbar Handle Color', 'c'),
            ('Indentation Ruler Color', 'IndentationRulerColor', 'c', (106, 111, 129)),
            ('Inserted Text Background', 'ReviewableChangeAddedTextColor', 'c', (1, 56, 31)),
            ('Removed Text Background', 'ReviewableChangeRemovedTextColor', 'c', (87, 30, 0)),
        ]),
    ]),
    ('Diagnostics', 'DebugSettings', [
        ('Performance', [
            ('Instance Count', 'InstanceCount', 'ro'),
            ('Player Count', 'PlayerCount', 'ro'),
            ('Data Model Count', 'DataModel', 'ro'),
            ('Job Count', 'JobCount', 'ro'),
        ]),
        ('Errors', [
            ('Report Sound Warnings', 'ReportSoundWarnings', 'b'),
            ('Is Script Stack Tracing Enabled', 'IsScriptStackTracingEnabled', 'b'),
        ]),
        ('Profile', [
            ('Roblox Version', 'RobloxVersion', 'ro'),
        ]),
        ('Benchmarking', [
            ('Tick Count Precise Override', 'TickCountPreciseOverride', 'e:TickCountSampleMethod'),
        ]),
    ]),
    ('Network', 'NetworkSettings', [
        ('Appearance', [
            ('Render Streamed Regions', 'RenderStreamedRegions', 'b'),
            ('Show Active Animation Asset', 'ShowActiveAnimationAsset', 'b'),
        ]),
        ('Diagnostics', [
            ('Print Stream Instance Quota', 'PrintStreamInstanceQuota', 'b'),
            ('Print PhysicsErrors', 'PrintPhysicsErrors', 'b'),
            ('Print Join Size Breakdown', 'PrintJoinSizeBreakdown', 'b'),
            ('Incoming Replication Lag (seconds)', 'IncomingReplicationLag', 'f'),
        ]),
        ('Advanced', [
            ('Randomize Test Join Order', 'RandomizeJoinInstanceOrder', 'b'),
        ]),
        ('Network Simulation', [
            ('Min Inbound Delay (0-500ms)', 'InboundNetworkMinDelayMs', 'f'),
            ('Min Outbound Delay (0-500ms)', 'OutboundNetworkMinDelayMs', 'f'),
            ('Inbound Jitter (0-500ms)', 'InboundNetworkJitterMs', 'f'),
            ('Outbound Jitter (0-500ms)', 'OutboundNetworkJitterMs', 'f'),
            ('Inbound Packet Loss (0-0.5%)', 'InboundNetworkLossPercent', 'f'),
            ('Outbound Packet Loss (0-0.5%)', 'OutboundNetworkLossPercent', 'f'),
        ]),
    ]),
    ('Physics', 'PhysicsSettings', [
        ('Performance', [
            ('Allow Sleep', 'AllowSleep', 'b'),
            ('Physics Environmental Throttle', 'PhysicsEnvironmentalThrottle', 'e:EnviromentalPhysicsThrottle'),
            ('Throttle Adjust Time', 'ThrottleAdjustTime', 'f'),
        ]),
        ('Display', [
            ('Are Anchors Shown', 'AreAnchorsShown', 'b'),
            ('Are Part Coords Shown', 'ArePartCoordsShown', 'b'),
            ('Are Unaligned Parts Shown', 'AreUnalignedPartsShown', 'b'),
            ('Are Model Coords Shown', 'AreModelCoordsShown', 'b'),
            ('Are Contact Islands Shown', 'AreContactIslandsShown', 'b'),
            ('Are World Coords Shown', 'AreWorldCoordsShown', 'b'),
            ('Are Terrain Replication Regions Shown', 'AreTerrainReplicationRegionsShown', 'b'),
            ('Are Owners Shown', 'AreOwnersShown', 'b'),
            ('Are Regions Shown', 'AreRegionsShown', 'b'),
            ('Are Awake Parts Highlighted', 'AreAwakePartsHighlighted', 'b'),
            ('Are Body Types Shown', 'AreBodyTypesShown', 'b'),
            ('Is Receive Age Shown', 'IsReceiveAgeShown', 'b'),
            ('Are Contact Points Shown', 'AreContactPointsShown', 'b'),
            ('Are Shapecasts Shown', 'DrawShapecast', 'b'),
            ('Are Joint Coordinates Shown', 'AreJointCoordinatesShown', 'b'),
            ('Are Mechanisms Shown', 'AreMechanismsShown', 'b'),
            ('Are Assemblies Shown', 'AreAssembliesShown', 'b'),
            ('Is Interpolation Throttle Shown', 'IsInterpolationThrottleShown', 'b'),
            ('Is Tree Shown', 'IsTreeShown', 'b'),
            ('Are Timesteps Shown', 'AreTimestepsShown', 'b', False),
            ('Show Collision Performance', 'AreCollisionCostsShown', 'b', False),
            ('Show fluid forces for selected or hovered mechanisms', 'ShowFluidForcesForSelectedOrHoveredMechanisms', 'b', False),
            ('Fluid Force Draw Scale', 'FluidForceDrawScale', 'f', 1.0),
        ]),
    ]),
    ('Rendering', 'RenderSettings', [
        ('Performance', [
            ('Editor Quality Level', 'EditQualityLevel', 'e:QualityLevel'),
        ]),
        ('Debug', [
            ('Mesh Detail Level', 'MeshPartDetailLevel', 'e:MeshPartDetailLevel'),
            ('Render CSG Triangles Debug', 'RenderCSGTrianglesDebug', 'b'),
            ('Show Bounding Boxes', 'ShowBoundingBoxes', 'b'),
            ('Auto FRM Level', 'AutoFRMLevel', 'i'),
            ('ReloadAssets', 'ReloadAssets', 'b'),
        ]),
        ('General', [
            ('Graphics Mode', 'GraphicsMode', 'e:GraphicsMode'),
            ('Export Merge By Material', 'ExportMergeByMaterial', 'b'),
            ('Frame Rate Manager', 'FrameRateManager', 'e:FramerateManagerMode'),
            ('Enable VR Mode', 'Enable VR Mode', 'b'),
        ]),
        ('Cache', [
            ('Mesh Cache Size', 'MeshCacheSize', 'i'),
        ]),
    ]),
]

# Enums that aren't Roblox enums (Theme is a StudioTheme object, Language a
# string) and how Studio spells some items in the dialog.
LOCAL_ENUMS = {
    '@StudioTheme': [('Default', 0), ('Light', 1), ('Dark', 2)],
    '@Language': [('SystemDefault', 0), ('English', 1)],
}
SHOWN = {
    ('ActionOnAutoResumeSync', 'DontResume'): 'Do not resume',
    ('ActionOnAutoResumeSync', 'KeepStudio'): 'Keep Studio version',
    ('ActionOnAutoResumeSync', 'KeepLocal'): 'Keep local version',
    ('ActionOnStopSync', 'AlwaysAsk'): 'Always ask',
    ('ActionOnStopSync', 'KeepLocalFiles'): 'Keep local files',
    ('ActionOnStopSync', 'DeleteLocalFiles'): 'Delete local files',
    ('DefaultScriptSyncFileType', 'Lua'): '.lua',
    ('DefaultScriptSyncFileType', 'Luau'): '.luau',
    ('CompletionAcceptanceBehavior', 'ReplaceOnEnterInsertOnTab'): 'Replace On Enter, Insert On Tab',
    ('CompletionAcceptanceBehavior', 'InsertOnEnterReplaceOnTab'): 'Insert On Enter, Replace On Tab',
}
RAW = {'MeshPartDetailLevel', 'GraphicsMode'}


def shown(enum, name):
    if (enum, name) in SHOWN:
        return SHOWN[(enum, name)]
    if enum in RAW:
        return name
    s = re.sub(r'(?<=[a-z])(?=[A-Z0-9])|(?<=[A-Z])(?=[A-Z][a-z])', ' ', name)
    return re.sub(r'(?<=[A-Za-z])(?=\d)', ' ', s)


def rs(s):
    return json.dumps(s, ensure_ascii=False)


def setting_default(cls, member):
    v = VALUES.get(cls)
    if not isinstance(v, dict):
        return None
    x = v.get(member)
    if not x or x[0] == 'ERR':
        return None
    return x


def color(v):
    # Color3 components as Studio stores them (f32); the dialog shows
    # floor(c * 255): Select Color 0.1 reads [25, 153, 255].
    return 'Dflt::C({}, {}, {})'.format(*[repr(float(c)) for c in v])


out = ['// @generated by checks/studio-settings/gen_schema.py: Studio Settings as',
       '// Studio 0.747 shows it, with additional transform gizmo settings.',
       '// Do not edit by hand.', '',
       'use super::{Def, Dflt, Kind};', '']
enum_consts = {}


def enum_const(en):
    if en in enum_consts:
        return enum_consts[en]
    items = LOCAL_ENUMS.get(en) or ENUMS.get(en)
    if items is None:
        sys.exit(f'unknown enum {en}')
    name = 'E_' + re.sub(r'\W', '', en).upper()
    enum_consts[en] = name
    body = ', '.join(f'({rs(n)}, {v}, {rs(shown(en, n))})' for n, v in items)
    out.append(f'const {name}: &[(&str, u32, &str)] = &[{body}];')
    return name


rows = []
for page, cls, cats in PAGES:
    for cat, items in cats:
        for row in items:
            label, member, kind = row[:3]
            given = row[3] if len(row) > 3 else None
            c = cls
            if member.startswith('@'):
                c, member = member[1:].split('.', 1)
            v = setting_default(c, member)
            if kind == 'b':
                d = v[1] if v else given
                assert isinstance(d, bool), (label, d)
                k, dv = 'Kind::Bool', f'Dflt::B({str(d).lower()})'
            elif kind in ('i', 'f'):
                d = v[1] if v else given
                assert d is not None, label
                k = 'Kind::Int' if kind == 'i' else 'Kind::Float'
                dv = f'Dflt::N({float(d)!r})'
            elif kind.startswith('e:'):
                en = kind[2:]
                ec = enum_const(en)
                name = v[2] if v and not en.startswith("@") else given
                items = LOCAL_ENUMS.get(en) or ENUMS[en]
                val = dict(items)[name]
                k, dv = f'Kind::Enum({rs(en.lstrip("@"))}, {ec})', f'Dflt::E({val})'
            elif kind == 'c':
                if v:
                    dv = color(v[1:4])
                else:
                    assert given, label
                    dv = color([c / 255 for c in given])
                k = 'Kind::Color'
            elif kind == 's':
                k, dv = 'Kind::Str', f'Dflt::S({rs(v[1] if v else given or "")})'
            elif kind == 'font':
                k, dv = 'Kind::Font', f'Dflt::F("Fira Mono", {float(given)!r})'
            elif kind == 'dir':
                k, dv = 'Kind::Dir', f'Dflt::Dir({rs(given)})'
            elif kind == 'ro':
                k, dv = 'Kind::ReadOnly', 'Dflt::Live'
            else:
                sys.exit(f'bad kind {kind}')
            rows.append(f'    Def {{ page: {rs(page)}, cat: {rs(cat)}, label: {rs(label)}, class: {rs(c)}, prop: {rs(member)}, kind: {k}, dflt: {dv} }},')

out.append('')
out.append(f'/// {len(rows)} rows, in the dialog\'s order.')
out.append('pub const DEFS: &[Def] = &[')
out += rows
out.append('];')
path = os.path.join(APP, 'src', 'studio_settings_schema.rs')
open(path, 'w').write('\n'.join(out) + '\n')
print(f'{path}: {len(rows)} rows')
