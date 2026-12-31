//! Studio purchase state and client/server transport. The only web calls here
//! obtain metadata. Confirmation never calls a purchase HTTP endpoint.
//! Bytecode: PurchasePrompt.{Thunks.completeRequest,Thunks.completePurchase,
//! Utils.isMockingPurchases,Network.getBalanceInfo} in DataModelPatch.rbxm.
use super::*;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

#[derive(Clone)]
pub(crate) struct HandlerConnection(Arc<AtomicBool>);

#[derive(Default)]
struct Disconnects(Vec<(Arc<AtomicBool>, mlua::Function)>);

/// A transferred connection can request disconnection, but only its owner
/// can call the Lua closure that removes the registration.
pub(crate) fn drain_disconnects(lua: &Lua) -> mlua::Result<()> {
    let callbacks: Vec<_> = match lua.app_data_mut::<Disconnects>() {
        Some(mut d) => {
            let mut callbacks = Vec::new();
            d.0.retain(|(live, f)| {
                if !live.load(Ordering::Acquire) { callbacks.push(f.clone()); false }
                else { Arc::strong_count(live) > 1 }
            });
            callbacks
        }
        None => return Ok(()),
    };
    for f in callbacks { f.call::<()>(())?; }
    Ok(())
}
impl mlua::UserData for HandlerConnection {
    fn add_fields<F: mlua::UserDataFields<Self>>(fields: &mut F) {
        fields.add_meta_field("__type", "RBXScriptConnection");
        fields.add_field_method_get("Connected", |_, this| Ok(this.0.load(Ordering::Acquire)));
    }
    fn add_methods<M: mlua::UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(mlua::MetaMethod::ToString, |_, _, ()| Ok("Connection"));
        for name in ["Disconnect", "disconnect"] {
            methods.add_method(name, |lua, this, ()| {
                this.0.store(false, Ordering::Release);
                drain_disconnects(lua)
            });
        }
    }
}
pub(super) fn connection(lua: &Lua, disconnect: mlua::Function) -> mlua::Result<mlua::AnyUserData> {
    if lua.app_data_ref::<Disconnects>().is_none() { lua.set_app_data(Disconnects::default()); }
    let live = Arc::new(AtomicBool::new(true));
    lua.app_data_mut::<Disconnects>().expect("disconnect queue installed").0.push((live.clone(), disconnect));
    lua.create_userdata(HandlerConnection(live))
}
const MARKER: &[u8] = b"\x01rustudio.web_social";
pub fn is_engine_msg(args: &[Xfer]) -> bool {
    matches!(args.first(), Some(Xfer::Str(s)) if s.as_ref() == MARKER)
}
pub fn engine_message(
    rt: &Runtime,
    inst: Ref,
    player: Ref,
    args: &[Xfer],
    map: &dyn Fn(Ref) -> Option<Ref>,
) {
    let lua = &rt.lua;
    let run = || -> mlua::Result<()> {
        let teleport = matches!(args.get(1), Some(Xfer::Str(s)) if s.as_ref() == b"__teleport");
        let social = matches!(args.get(1), Some(Xfer::Str(s)) if s.as_ref() == b"__social");
        let cancel = matches!(args.get(1), Some(Xfer::Str(s)) if s.as_ref() == b"__cancel");
        let shop = matches!(args.get(1), Some(Xfer::Str(s)) if s.as_ref() == b"__shop");
        let bulk = matches!(args.get(1), Some(Xfer::Str(s)) if s.as_ref() == b"__bulk");
        let module: Table = lua.named_registry_value(if bulk {
            "web_social.bulk"
        } else if shop {
            "web_social.shop"
        } else if cancel {
            "web_social.cancel_subscription"
        } else if social {
            "web_social.social_prompts"
        } else if teleport {
            "web_social.teleport_module"
        } else {
            "web_social.purchase"
        })?;
        let f: mlua::Function = module.get("receive")?;
        let mut values = vec![inst_value(lua, inst)?, inst_value(lua, player)?];
        for arg in args.iter().skip(if teleport || social || cancel || shop || bulk { 2 } else { 1 }) {
            values.push(import(lua, arg, map)?)
        }
        f.call::<()>(MultiValue::from_vec(values))
    };
    if let Err(e) = run() {
        if let Ok(mut w) = world(lua) {
            w.output.push((
                Level::Error,
                format!("MarketplaceService: {}", error_message(&e)),
            ))
        }
    }
    rt.dispatch();
}
pub fn install(lua: &Lua) -> mlua::Result<()> {
    let ctx = lua.create_table()?;
    ctx.set(
        "connection",
        lua.create_function(|lua, disconnect: mlua::Function| connection(lua, disconnect))?,
    )?;
    ctx.set(
        "receipt_name",
        lua.create_function(|_, v: Value| {
            Ok(crate::ltypes::enum_arg(Some(&v), "ReceiptType", "DeveloperProduct")?.name)
        })?,
    )?;
    ctx.set(
        "owned",
        lua.create_function(|lua, (kind, user, id): (String, i64, i64)| {
            if matches!(kind.as_str(), "GamePass" | "Bundle" | "Asset") && id > 0 {
                state(lua)?.raw_set(format!("owned:{kind}:{user}:{id}"), true)?;
            }
            Ok(())
        })?,
    )?;
    ctx.set(
        "server",
        lua.create_function(|lua, ()| Ok(world(lua)?.side == Side::Server))?,
    )?;
    ctx.set(
        "client",
        lua.create_function(|lua, ()| Ok(world(lua)?.side == Side::Client))?,
    )?;
    ctx.set(
        "peer",
        lua.create_function(|lua, ()| Ok(world(lua)?.has_peer))?,
    )?;
    ctx.set(
        "warn",
        lua.create_function(|lua, text: String| {
            world(lua)?.output.push((Level::Warn, text));
            Ok(())
        })?,
    )?;
    ctx.set(
        "log_error",
        lua.create_function(|lua, text: String| {
            world(lua)?.output.push((Level::Error, text));
            Ok(())
        })?,
    )?;
    ctx.set(
        "fast_flag",
        lua.create_function(|lua, name: String| {
            Ok(crate::runtime::domains::services::core_members::fast_flag(lua, &name))
        })?,
    )?;
    ctx.set(
        "third_party_sales_allowed",
        lua.create_function(|_, ()| Ok(rustudio_core::experience_security::third_party_sales_allowed()))?,
    )?;
    ctx.set(
        "creator_id",
        lua.create_function(|lua, ()| {
            let w = world(lua)?;
            let d = w.d();
            let cid = match d.prop(d.dom.root_ref(), "CreatorId") {
                Some(Variant::Int64(n)) => n,
                Some(Variant::Int32(n)) => i64::from(n),
                _ => 0,
            };
            Ok(cid)
        })?,
    )?;
    ctx.set(
        "game_id",
        lua.create_function(|lua, ()| {
            let w = world(lua)?;
            let d = w.d();
            let gid = match d.prop(d.dom.root_ref(), "GameId") {
                Some(Variant::Int64(n)) => n,
                Some(Variant::Int32(n)) => i64::from(n),
                _ => 0,
            };
            Ok(gid)
        })?,
    )?;
    ctx.set(
        "currency_name",
        lua.create_function(|_, v: Value| {
            if v.is_nil() {
                return Ok("Default".to_string());
            }
            Ok(crate::ltypes::enum_arg(Some(&v), "CurrencyType", "Default")?.name)
        })?,
    )?;
    ctx.set(
        "has_purchase_prompt_app",
        lua.create_function(|lua, ()| {
            let w = world(lua)?;
            let d = w.d();
            let root = d.dom.root_ref();
            let has = d
                .dom
                .get_by_ref(root)
                .and_then(|r| {
                    r.children()
                        .iter()
                        .copied()
                        .find(|c| d.class_of(*c).is_some_and(|k| k == "CoreGui"))
                })
                .and_then(|cg| {
                    d.dom.get_by_ref(cg).and_then(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .find(|c| d.dom.get_by_ref(*c).is_some_and(|ch| ch.name == "PurchasePromptApp"))
                    })
                })
                .is_some();
            Ok(has)
        })?,
    )?;
    ctx.set(
        "isplayer",
        lua.create_function(|lua, v: Value| {
            Ok(opt_inst(&v)
                .and_then(|r| inst_meta(lua, r).ok())
                .is_some_and(|(c, _, _)| rustudio_core::doc::is_a(&c, "Player")))
        })?,
    )?;
    ctx.set(
        "send",
        lua.create_function(|lua, args: MultiValue| {
            let _inst = args
                .front()
                .and_then(opt_inst)
                .ok_or_else(|| rt_err("Instance expected"))?;
            let mut xs = vec![Xfer::Str(MARKER.into())];
            for v in args.iter().skip(1) {
                xs.push(export(v)?);
            }
            let inst = world(lua)?.d().dom.root_ref();
            world(lua)?.outbox.push(RemoteMsg {
                inst,
                target: None,
                kind: RemoteKind::Event,
                args: xs,
            });
            Ok(())
        })?,
    )?;
    ctx.set(
        "fire",
        lua.create_function(|lua, args: MultiValue| {
            let inst = args
                .front()
                .and_then(opt_inst)
                .ok_or_else(|| rt_err("Instance expected"))?;
            let Value::String(name) = arg(&args, 1) else {
                return Err(rt_err("Event expected"));
            };
            world(lua)?.fire(
                inst,
                &name.to_str()?,
                args.iter().skip(2).cloned().collect(),
            );
            Ok(())
        })?,
    )?;
    ctx.set("mock_subscription",lua.create_function(|lua,value:Value| {
        let player=opt_inst(&value).ok_or_else(||rt_err("Player expected"))?;
        // Native mock signal handler calls the HasRobloxSubscription
        // descriptor binding is.
        store_prop(lua,player,"HasRobloxSubscription",Variant::Bool(true))
    })?)?;
    ctx.set("subscription_begin",lua.create_function(|lua,()| {
        http::background(lua,|session,scope| {
            rustudio_account::web_social::subscription_prompt_products(&session,&scope).map_err(|e|e.to_string())
        })
    })?)?;
    ctx.set("poll",lua.globals().get::<mlua::Function>("__ws_poll")?)?;
    lua.globals()
        .set("__ws_send", ctx.get::<mlua::Function>("send")?)?;
    let module: Table = lua
        .load(SOURCE)
        .set_name("=rustudio.web_social.purchase")
        .call(ctx)?;
    let methods: Table = module.get("methods")?;
    let target: Table = lua.globals().get("__rs_lua_methods")?;
    for entry in methods.pairs::<String, mlua::Function>() {
        let (k, v) = entry?;
        target.set(k, v)?
    }
    lua.set_named_registry_value("web_social.purchase", module)
}

pub const SOURCE: &str = r#"
local ctx=...
local pending={};local client={};local queue={};local active;local waiting={};local in_flight={}
local module={methods={}};local bound_handlers={}
local names={PromptPurchase='Asset',PromptGamePassPurchase='GamePass',PromptProductPurchase='Product',PromptBundlePurchase='Bundle',PromptSubscriptionPurchase='Subscription',PromptPremiumPurchase='RobloxSubscription',PromptRobloxSubscriptionPurchase='RobloxSubscription'}
local events={Asset='PromptPurchaseFinished',GamePass='PromptGamePassPurchaseFinished',Product='PromptProductPurchaseFinished',Bundle='PromptBundlePurchaseFinished',Subscription='PromptSubscriptionPurchaseFinished'}
local titles={Asset='Buy item',GamePass='Buy Pass',Product='Buy Product',Bundle='Buy Bundle',Subscription='Subscribe',VIPServer='Buy Private Server',Commerce='Buy item'}
local function guid() return ctx.guid and ctx.guid() or game:GetService('HttpService'):GenerateGUID(false) end
local function schedule(f) if ctx.schedule then ctx.schedule(f) else task.spawn(f) end end
local function log_warn(msg) if ctx.warn then ctx.warn(msg) else warn(msg) end end
local function log_err(msg) if ctx.log_error then ctx.log_error(msg) else warn(msg) end end
local function is_local_player(player)
    if ctx.islocal then return ctx.islocal(player) end
    return ctx.server() or player==game:GetService('Players').LocalPlayer
end
local function is_client_ctx()
    if ctx.client then return ctx.client() end
    return not ctx.server()
end
local function resolve_currency(currency_type)
    if currency_type==nil then
        return (ctx.currency_default) or (Enum and Enum.CurrencyType and Enum.CurrencyType.Default)
    end
    if ctx.currency_name then
        local cname=ctx.currency_name(currency_type)
        if Enum and Enum.CurrencyType and Enum.CurrencyType[cname] then return Enum.CurrencyType[cname] end
        return cname
    end
    return currency_type
end
local function currency_wire_name(currency_type)
    if currency_type==nil then return 'Default' end
    if ctx.currency_name then return ctx.currency_name(currency_type) end
    if type(currency_type)=='string' then return currency_type end
    if type(currency_type)=='table' or typeof(currency_type)=='EnumItem' then return currency_type.Name or 'Default' end
    return 'Default'
end
local function fire(request,purchased)
    if request.kind=='RobloxSubscription' then
        ctx.fire(request.service,'PromptRobloxSubscriptionPurchaseFinished',request.player,purchased);return
    end
    if request.kind=='Commerce' then
        ctx.fire(request.service,'PromptCommerceProductPurchaseFinished',request.player,request.id);return
    end
    if request.kind=='VIPServer' then
        return
    end
    if purchased and ctx.owned then ctx.owned(request.kind,request.player.UserId,request.id) end
    local who=request.kind=='Product' and request.player.UserId or request.player
    ctx.fire(request.service,events[request.kind],who,request.id,purchased)
end
local function dispatch_entry(id,entry)
    if in_flight[id] or entry.running then
        log_err('ReceiptId '..tostring(id)..' already being processed.')
        return
    end
    local rkind=entry.receipt_kind or 'DeveloperProduct'
    local bindings=bound_handlers[rkind]
    local bound
    if rkind=='DeveloperProduct' then
        bound=bindings and (bindings.products[entry.product_id] or bindings.catchall)
    else
        bound=bindings and bindings.catchall
        if not bound then
            -- RobuxTransferSender / RobuxTransferReceiver auto-approve if no transfer handler is bound.
            waiting[id]=nil
            return
        end
    end
    local callback
    if bound then callback=bound.callback
    elseif rkind=='DeveloperProduct' then
        if ctx.callback then callback=ctx.callback(entry.service)
        else callback=__rs_get_callback(entry.service,'ProcessReceipt') end
    end
    if not callback then return end
    entry.running=true
    in_flight[id]=true
    schedule(function()
        local results=table.pack(pcall(callback,entry.receipt))
        entry.running=false
        in_flight[id]=nil
        if not results[1] then error(results[2],0) end
        local decision=results[2]
        if bound then
            if results.n~=2 then error(string.format('BindReceiptHandler callback must return a single Enum.ReceiptDecision value, got %d return values',results.n-1),0) end
            local processed=ctx.processed or Enum.ReceiptDecision.Processed
            local not_processed=ctx.not_processed or Enum.ReceiptDecision.NotProcessedYet
            if decision~=processed and decision~=not_processed then error('BindReceiptHandler callback must return an Enum.ReceiptDecision value',0) end
            if decision==processed then waiting[id]=nil end
        elseif decision==(ctx.granted or Enum.ProductPurchaseDecision.PurchaseGranted) then
            waiting[id]=nil
        end
    end)
end
function module.dispatch_receipt(id)
    local entry=waiting[id]
    if entry then dispatch_entry(id,entry) end
end
local function receipt(request)
    if request.kind~='Product' or request.receipt then return end
    local place_id=ctx.place and ctx.place() or game.PlaceId
    local channel
    if ctx.purchase_channel then
        channel=ctx.purchase_channel(place_id)
    elseif Enum and Enum.ProductPurchaseChannel then
        channel=(tonumber(place_id) or 0)>0 and Enum.ProductPurchaseChannel.InExperience or Enum.ProductPurchaseChannel.ExperienceDetailsPage
    end
    request.receipt={
        PurchaseId=guid(),
        PlayerId=request.player.UserId,
        ProductId=request.id,
        PlaceIdWherePurchased=place_id,
        CurrencySpent=request.price or 0,
        CurrencyType=ctx.robux or (Enum and Enum.CurrencyType and Enum.CurrencyType.Robux),
        ReceiptType=ctx.receipt_type or (Enum and Enum.ReceiptType and Enum.ReceiptType.DeveloperProduct),
        ProductPurchaseChannel=channel,
    }
    waiting[request.receipt.PurchaseId]={
        receipt=request.receipt,
        receipt_kind='DeveloperProduct',
        player_id=request.player.UserId,
        product_id=request.id,
        service=request.service,
        running=false,
    }
    for id,entry in waiting do
        if entry.receipt_kind=='DeveloperProduct' and entry.player_id==request.player.UserId then
            dispatch_entry(id,entry)
        end
    end
end
local function enqueue_transfer_receipt(service,rkind,player_id,transfer_id,amount)
    local place_id=ctx.place and ctx.place() or game.PlaceId
    local pid=guid()
    local rtype_val
    if ctx.receipt_enum then
        rtype_val=ctx.receipt_enum(rkind)
    elseif Enum and Enum.ReceiptType then
        rtype_val=Enum.ReceiptType[rkind]
    else
        rtype_val=rkind
    end
    local r={
        PurchaseId=pid,
        PlayerId=player_id,
        TransferRequestId=transfer_id,
        PlaceIdWherePurchased=place_id,
        CurrencySpent=amount,
        CurrencyType=ctx.robux or (Enum and Enum.CurrencyType and Enum.CurrencyType.Robux),
        ReceiptType=rtype_val,
    }
    waiting[pid]={
        receipt=r,
        receipt_kind=rkind,
        player_id=player_id,
        service=service,
        running=false,
    }
    dispatch_entry(pid,waiting[pid])
    return pid
end
local function complete_server(token,player,purchased)
    local request=pending[token]
    if not request or request.player~=player then return end
    pending[token]=nil
    fire(request,purchased and request.purchased==true)
end
function module.close(token)
    local request=client[token]
    if not request or request.closed then return end
    request.closed=true
    if request.gui then request.gui:Destroy() end
    client[token]=nil;active=nil
    local purchased=request.purchased==true
    if not request.signaled then
        if ctx.server() and not ctx.peer() then complete_server(token,request.player,purchased)
        else fire(request,purchased);if ctx.peer() then ctx.send(request.service,'complete',token,purchased) end end
    end
    module.pump()
end
function module.confirm(token)
    local request=client[token]
    if not request or request.closed or request.purchased or request.error then return end
    request.purchased=true
    if ctx.peer() and not ctx.server() then ctx.send(request.service,'purchase',token,request.price)
    else
        local server=pending[token];if server then server.purchased=true;receipt(server) end
        if request.kind=='RobloxSubscription' and ctx.mock_subscription then ctx.mock_subscription(request.player) end
    end
    if request.kind=='RobloxSubscription' then
        -- completeRobloxSubscriptionUpsellFlow signals first, then waits for
        -- the mock server property replication (measured Client timeout: eight seconds).
        request.signaled=true
        if ctx.server() and not ctx.peer() then complete_server(token,request.player,true)
        else fire(request,true);if ctx.peer() then ctx.send(request.service,'complete',token,true) end end
        schedule(function()
            local start=os.clock()
            while not request.player.HasRobloxSubscription and os.clock()-start<8 do task.wait() end
            module.close(token)
        end)
        return
    end
    if ctx.present then return ctx.present(request,'complete',function()module.close(token)end) end
    local started=os.clock()
    if request.label then request.label.Text='Loading...' end
    if request.buy then request.buy.Visible=false end
    if request.cancel then request.cancel.Visible=false end
    task.delay(math.max(0,1-(os.clock()-started)),function()
        if request.closed then return end
        request.label.Text='Your purchase of '..(request.name or tostring(request.id))..' succeeded!'
        request.cancel.Text='OK';request.cancel.Visible=true
    end)
end
-- RobloxSubscriptionPurchaseApp: direct REST product selection is the active
-- online Client path. The first valid period product is selected; an empty list
-- shows AlreadySubscribed. Payment-session failures are swallowed by Network.
local function subscription_info()
    if ctx.metadata then return ctx.metadata('RobloxSubscription') end
    local token=ctx.subscription_begin()
    while true do
        local done,body,err=ctx.poll(token)
        if done then
            if err then error(err,0) end
            return game:GetService('HttpService'):JSONDecode(body)
        end
        task.wait()
    end
end
local function render_subscription(request)
    local gui=Instance.new('ScreenGui');gui.Name='RobloxSubscriptionPurchaseOverlay';gui.ResetOnSpawn=false;gui.DisplayOrder=1000
    local frame=Instance.new('Frame');frame.Name='Sheet';frame.Size=UDim2.fromOffset(440,420);frame.Position=UDim2.new(.5,-220,.5,-210);frame.BackgroundColor3=Color3.fromRGB(35,37,39);frame.Parent=gui
    local function label(name,text,y,h,size)
        local l=Instance.new('TextLabel');l.Name=name;l.BackgroundTransparency=1;l.Position=UDim2.fromOffset(20,y);l.Size=UDim2.new(1,-40,0,h);l.Text=text;l.TextSize=size or 18;l.TextWrapped=true;l.TextColor3=Color3.new(1,1,1);l.Parent=frame;return l
    end
    label('Title',request.error and (request.already and 'Good news' or 'Something went wrong') or 'Get Roblox Plus',16,44,24)
    if request.error then
        label('Message',request.already and 'You are already subscribed to Plus.' or "We couldn't complete this right now. Please try again.",80,110)
    else
        label('Features','Discounts on items and avatars\nCustomize with profile frames and app themes\nFree private servers\nSend Robux for free',76,148)
        label('Price',request.display_price or '',228,40,22)
        label('LegalDisclosure',request.trial and ('By clicking “Try it for free,” you agree to the Roblox Subscription Terms. Your free trial will end in '..request.trial..' and you will be charged automatically each month and can cancel at any time.') or 'By subscribing, you agree to the Roblox Subscription Terms. You will be charged automatically each month and can cancel at any time.',276,66,14)
    end
    local close=Instance.new('TextButton');close.Name='CloseAffordance';close.Text='×';close.Size=UDim2.fromOffset(32,32);close.Position=UDim2.new(1,-40,0,8);close.Parent=frame
    close.Activated:Connect(function()module.close(request.token)end)
    local buy=Instance.new('TextButton');buy.Name=request.error and 'OK' or 'Subscribe';buy.Modal=true;buy.Size=UDim2.new(1,-40,0,42);buy.Position=UDim2.fromOffset(20,358);buy.Text=request.error and 'OK' or request.trial and 'Try it for free' or 'Subscribe';buy.TextSize=18;buy.Parent=frame
    buy.Activated:Connect(function()if request.error then module.close(request.token)else module.confirm(request.token)end end)
    gui.Parent=request.player:FindFirstChild('PlayerGui') or game:GetService('CoreGui');request.gui=gui
end
local function price_text(request)
    if (request.kind=='Subscription' or request.kind=='Commerce') and type(request.display_price)=='string' and request.display_price~='' then
        return 'Price: '..request.display_price
    end
    local p=tonumber(request.price) or 0
    return p>0 and ('Price: R$ '..tostring(p)) or 'Free'
end
local function render(request)
    if ctx.present then return ctx.present(request,'prompt',function()module.close(request.token)end,function()module.confirm(request.token)end) end
    if request.kind=='RobloxSubscription' then return render_subscription(request) end
    local gui=Instance.new('ScreenGui');gui.Name='PurchasePrompt';gui.ResetOnSpawn=false;gui.DisplayOrder=1000
    local frame=Instance.new('Frame');frame.Name='ProductPurchasePrompt';frame.Size=UDim2.fromOffset(440,308);frame.Position=UDim2.new(.5,-220,.5,-154);frame.BackgroundColor3=Color3.fromRGB(35,37,39);frame.Parent=gui
    local heading=request.error and 'Error' or (titles[request.kind] or 'Buy item')
    local title=Instance.new('TextLabel');title.Name='Title';title.Size=UDim2.new(1,-48,0,40);title.Position=UDim2.fromOffset(16,12);title.BackgroundTransparency=1;title.TextColor3=Color3.new(1,1,1);title.TextSize=22;title.Text=heading;title.Parent=frame
    local prompt_verb=request.kind=='Subscription' and 'subscribe to' or 'buy'
    local label=Instance.new('TextLabel');label.Name='Message';label.Size=UDim2.new(1,-32,0,76);label.Position=UDim2.fromOffset(16,56);label.BackgroundTransparency=1;label.TextColor3=Color3.new(1,1,1);label.TextSize=18;label.TextWrapped=true;label.Text=request.error and (request.message or 'Your purchase failed because something went wrong. Your account has not been charged. Please try again later.') or ('Would you like to '..prompt_verb..' "'..(request.name or tostring(request.id or ''))..'"?');label.Parent=frame
    local price=Instance.new('TextLabel');price.Name='Price';price.Size=UDim2.new(1,-32,0,28);price.Position=UDim2.fromOffset(16,138);price.BackgroundTransparency=1;price.TextColor3=Color3.fromRGB(230,230,230);price.TextSize=16;price.Text=price_text(request);price.Visible=not request.error;price.Parent=frame
    local disclaimer=Instance.new('TextLabel');disclaimer.Name='TestPurchaseText';disclaimer.Size=UDim2.new(1,-32,0,42);disclaimer.Position=UDim2.fromOffset(16,172);disclaimer.BackgroundTransparency=1;disclaimer.TextColor3=Color3.fromRGB(190,190,190);disclaimer.TextSize=14;disclaimer.TextWrapped=true;disclaimer.Text='This is a test purchase. Your account will not be charged.';disclaimer.Visible=not request.error;disclaimer.Parent=frame
    local cancel=Instance.new('TextButton');cancel.Name='Cancel';cancel.Modal=true;cancel.Size=UDim2.fromOffset(192,40);cancel.Position=UDim2.fromOffset(16,248);cancel.Text=request.error and 'OK' or 'Cancel';cancel.TextSize=18;cancel.Parent=frame
    local buy=Instance.new('TextButton');buy.Name='Buy';buy.Modal=true;buy.Size=UDim2.fromOffset(192,40);buy.Position=UDim2.fromOffset(232,248);buy.Text=request.kind=='Subscription' and 'Subscribe' or 'Buy';buy.TextSize=18;buy.Visible=not request.error;buy.Parent=frame
    local close=Instance.new('TextButton');close.Name='CloseAffordance';close.Text='×';close.Size=UDim2.fromOffset(32,32);close.Position=UDim2.new(1,-40,0,8);close.Parent=frame
    close.Activated:Connect(function()module.close(request.token)end)
    cancel.Activated:Connect(function()module.close(request.token)end)
    buy.Activated:Connect(function()module.confirm(request.token)end)
    -- rustudio's renderer currently draws PlayerGui. The modal is engine-owned
    -- and ResetOnSpawn=false, matching the CoreGui prompt lifetime.
    gui.Parent=request.player:FindFirstChild('PlayerGui') or game:GetService('CoreGui')
    request.gui=gui;request.label=label;request.buy=buy;request.cancel=cancel
end
local function check_third_party_blocked(request,info)
    if request.kind~='Asset' and request.kind~='GamePass' and request.kind~='Product' then return false end
    if ctx.third_party_sales_allowed and ctx.third_party_sales_allowed() then return false end
    if not ctx.third_party_sales_allowed then return false end
    local exp_creator=tonumber(ctx.creator_id and ctx.creator_id() or 0) or 0
    local exp_game=tonumber(ctx.game_id and ctx.game_id() or 0) or 0
    local item_creator=tonumber(
        (type(info.Creator)=='table' and (info.Creator.CreatorTargetId or info.Creator.Id))
        or (type(info.creator)=='table' and (info.creator.creatorId or info.creator.id))
        or info.CreatorId
    ) or 0
    local item_universe=tonumber(info.UniverseId or info.universeId) or 0
    if exp_creator>0 and item_creator>0 and item_creator~=exp_creator then return true end
    if exp_game>0 and item_universe>0 and item_universe~=exp_game then return true end
    return false
end
function module.pump()
    if active or #queue==0 then return end
    local request=table.remove(queue,1);active=request.token;client[request.token]=request
    schedule(function()
        local ok,info=pcall(function()
            if request.kind=='RobloxSubscription' then return subscription_info() end
            if request.kind=='VIPServer' then
                if ctx.metadata then return ctx.metadata('VIPServer') end
                return {Name='Private Server',PriceInRobux=0,IsForSale=true}
            end
            if request.kind=='Commerce' then
                if ctx.metadata then return ctx.metadata('Commerce',request.id) end
                local ok_c,cinfo=pcall(function()return game:GetService('CommerceService'):GetCommerceProductInfoAsync(request.id)end)
                if ok_c and type(cinfo)=='table' then
                    local item=type(cinfo.Item)=='table' and cinfo.Item or {}
                    return {Name=item.Name or tostring(request.id),DisplayPrice=item.DisplayPrice or '',IsForSale=cinfo.IsForSale~=false}
                end
                return {Name=tostring(request.id),DisplayPrice='',IsForSale=true}
            end
            if ctx.metadata then return ctx.metadata(request.kind,request.id) end
            local m=game:GetService('MarketplaceService')
            if request.kind=='Subscription' then return m:GetSubscriptionProductInfoAsync(request.id) end
            local info=request.kind=='Bundle' and __ws_bundle_details(request.id) or m:GetProductInfoAsync(request.id,Enum.InfoType[request.kind])
            if request.kind=='Asset' then info.__owned=m:PlayerOwnsAssetAsync(request.player,request.id)
            elseif request.kind=='Bundle' then info.__owned=m:PlayerOwnsBundleAsync(request.player,request.id)
            elseif request.kind=='GamePass' then info.__owned=m:UserOwnsGamePassAsync(request.player.UserId,request.id) end
            return info
        end)
        if request.closed then return end
        request.error=not ok
        if ok and request.kind=='RobloxSubscription' then
            if type(info)~='table' then request.error=true;info={} end
            local product
            for _,p in type(info.products)=='table' and info.products or {} do
                if type(p)=='table' and type(p.periodType)=='string' and p.periodType~='' then product=p;break end
            end
            if not product then request.already=not request.error;request.error=true
            else
                request.id=tostring(product.productKey and product.productKey.id or '')
                local period=string.lower(product.periodType)
                request.display_price=tostring(product.localizedPriceDisplayString or '')..'/'..period
                for _,offer in type(product.eligibleOffers)=='table' and product.eligibleOffers or {} do
                    if offer.offerType=='FreeTrial' and type(offer.freeTrialOffer)=='table' then
                        local trial=offer.freeTrialOffer;local duration=tonumber(trial.duration) or 0
                        local unit=string.lower(tostring(trial.periodType or ''))
                        request.trial=tostring(duration)..' '..unit..(duration==1 and '' or 's')
                        request.display_price=request.trial..' free, then '..request.display_price;break
                    end
                end
            end
        elseif ok then
            request.name=info.Name or info.name or tostring(request.id or '')
            request.price=info.PriceInRobux or info.priceInRobux or info.price or (info.product and info.product.priceInRobux) or 0
            request.display_price=info.DisplayPrice or info.displayPrice
            if info.__owned then request.error=true;request.message='You already own this item. Your account has not been charged.'
            elseif info.IsForSale==false or info.isForSale==false or (info.product and info.product.isForSale==false) then request.error=true;request.message='This item is not currently for sale. Your account has not been charged.'
            elseif check_third_party_blocked(request,info) then request.error=true;request.message='This item cannot be purchased because third-party sales are not allowed in this experience.' end
            if pending[request.token] then pending[request.token].price=request.price end
        end
        render(request)
    end)
end
local function local_prompt(service,token,player,kind,id,equip,currency)
    local equip_bool=equip==nil and true or (equip==true)
    local currency_val=resolve_currency(currency)
    if not ctx.present and ctx.has_purchase_prompt_app and ctx.has_purchase_prompt_app() then
        if kind == 'Asset' then
            ctx.fire(service, 'PromptPurchaseRequestedV2', player, id, equip_bool, currency_val, '', '')
            return
        elseif kind == 'GamePass' then
            ctx.fire(service, 'PromptGamePassPurchaseRequested', player, id)
            return
        elseif kind == 'Product' then
            ctx.fire(service, 'PromptProductPurchaseRequested', player, id, equip_bool, currency_val)
            return
        elseif kind == 'Bundle' then
            ctx.fire(service, 'PromptBundlePurchaseRequested', player, id)
            return
        elseif kind == 'Subscription' then
            ctx.fire(service, 'PromptSubscriptionPurchaseRequested', id)
            return
        elseif kind == 'RobloxSubscription' then
            ctx.fire(service, 'PromptPremiumPurchaseRequested', player)
            return
        elseif kind == 'VIPServer' then
            ctx.fire(service, 'PromptVIPServerPurchaseRequested')
            return
        elseif kind == 'Commerce' then
            ctx.fire(service, 'PromptCommerceProductPurchaseRequested', id)
            return
        end
    end
    table.insert(queue,{service=service,token=token,player=player,kind=kind,id=id,equip=equip_bool,currency=currency_val})
    module.pump()
end
function module.receive(service,sender,verb,token,a,b,c,d,e)
    if verb=='prompt' and not ctx.server() then
        local target_svc
        if b=='Commerce' then
            target_svc=ctx.commerce_service and ctx.commerce_service() or game:GetService('CommerceService')
        else
            target_svc=ctx.service and ctx.service() or game:GetService('MarketplaceService')
        end
        return local_prompt(target_svc,token,a,b,c,d,e)
    end
    if not ctx.server() then return end
    local request=pending[token]
    if not request or request.player~=sender then return end
    if verb=='purchase' and not request.purchased then
        request.purchased=true;request.price=tonumber(a) or 0;receipt(request)
        if request.kind=='RobloxSubscription' and ctx.mock_subscription then ctx.mock_subscription(request.player) end
    elseif verb=='complete' then complete_server(token,sender,a) end
end
function module.methods.BindReceiptHandler(service,kind,callback,filter)
    if kind==nil then error('Argument 1 missing or nil',2) end
    if type(callback)~='function' then error('Argument 2 missing or nil',2) end
    if not ctx.server() then error('BindReceiptHandler can only be called from the server',0) end
    local name=ctx.receipt_name and ctx.receipt_name(kind) or kind.Name
    if name~='DeveloperProduct' and name~='RobuxTransferSender' and name~='RobuxTransferReceiver' then error('Unable to cast value to ReceiptType',0) end
    if filter~=nil and type(filter)~='table' then error('Unable to cast value to Array',0) end
    local ids={}
    for _,id in filter or {} do
        local n=tonumber(id);if not n then error('Unable to cast '..type(id)..' to int64',0) end
        ids[math.floor(n)]=true
    end
    if name~='DeveloperProduct' and next(ids) then error('BindReceiptHandler: filters are not supported for RobuxTransfer receipt types',0) end
    local bindings=bound_handlers[name] or {products={}};bound_handlers[name]=bindings
    local catchall=next(ids)==nil
    if catchall and bindings.catchall then error('BindReceiptHandler: a catch-all handler is already registered for this ReceiptType',0) end
    for id in ids do if bindings.products[id] then error('BindReceiptHandler: a handler is already registered for this ReceiptType and ProductId',0) end end
    local entry={callback=callback}
    if catchall then bindings.catchall=entry else for id in ids do bindings.products[id]=entry end end
    return ctx.connection(function()
        if bindings.catchall==entry then bindings.catchall=nil end
        for id in ids do if bindings.products[id]==entry then bindings.products[id]=nil end end
    end)
end
local function validate_subscription_id(id)
    if id=='' then error('Missing SubscriptionId',0) end
    local prefix,numeric=string.match(id,'^([a-zA-Z]+)%-(%d+)$')
    if #id>25 or not prefix or #prefix>5 or #numeric>19 then error('Invalid SubscriptionId',0) end
end
local function valid_commerce_id(id)
    if type(id)~='string' then return false end
    local numeric=string.gsub(id,'^COM%-','')
    return #numeric>=1 and #numeric<=20 and string.match(numeric,'^%d+$')~=nil
end
for method,kind in names do
    module.methods[method]=function(service,player,id,equip,currency)
        if kind=='Subscription' then
            if id==nil then error('Argument 2 missing or nil',0) end
            if type(id)~='string' then
                if type(id)=='number' then id=tostring(id)
                else
                    __rs_warn_string_param(id,2)
                    id=tostring(id)
                end
            end
            if player==nil then error('First argument to PromptSubscriptionPurchase must be a player',0) end
            if typeof(player)~='Instance' then error('Unable to cast value to Object',0) end
            if not ctx.isplayer(player) then error('First argument to PromptSubscriptionPurchase must be a player',0) end
            validate_subscription_id(id)
            if not ctx.server() and not is_local_player(player) then
                error('Can only call PromptSubscriptionPurchase from LocalScript on the local player',0)
            end
        else
            if not ctx.isplayer(player) then
                if method=='PromptPremiumPurchase' and player~=nil then error('First argument to PromptPremiumPurchase must be a Player',0) end
                error('Argument 1 missing or nil',2)
            end
            if kind=='RobloxSubscription' then
                if method=='PromptRobloxSubscriptionPurchase' and (tonumber(player.UserId) or 0)<1 then
                    log_warn('MarketplaceService:promptRobloxSubscriptionPurchase() was called on a guest, please use this call only on players with an account.');return
                end
                if not ctx.server() and not is_local_player(player) then
                    if method=='PromptPremiumPurchase' then error('Can only call PromptPremiumPurchase from LocalScript on the local player',0) end
                    error('Can only call PromptRobloxSubscriptionPurchase from LocalScript on the local player',0)
                end
            elseif kind=='Bundle' then
                if (tonumber(player.UserId) or 0)<=0 then
                    log_warn('MarketplaceService:PromptBundlePurchase() was called on a guest, please use this call only on players with an account.');return
                end
                if not ctx.server() and not is_local_player(player) then
                    log_warn('MarketplaceService:PromptBundlePurchase: called from a local script, but not called on a local player. Local scripts can only prompt the local player.');return
                end
            elseif kind=='Asset' then
                if not ctx.server() and not is_local_player(player) then
                    log_warn('MarketplaceService:PromptPurchase called from a local script, but not called on a local player. Local scripts can only prompt the local player.');return
                end
            elseif kind=='GamePass' then
                if not ctx.server() and not is_local_player(player) then
                    log_warn('MarketplaceService:PromptGamePassPurchase was called from a local script, but was not called on the local player. Local scripts can only call this function on the local player.');return
                end
            end
        end
        if kind~='Subscription' and kind~='RobloxSubscription' then
            id=tonumber(id)
            if not id then error('Argument 2 missing or nil',2) end
            if id<=0 then
                if kind=='GamePass' then error('MarketplaceService::PromptGamePassPurchase() was called with an invalid game pass id (supplied game pass id was less than zero)',0)
                elseif kind=='Bundle' then error('MarketplaceService:PromptBundlePurchase: second argument is not a valid bundleId (supplied bundleId was less than 0)',0)
                else error('MarketplaceService:PromptPurchase() second argument is not a valid '..(kind=='Product' and 'productId' or 'assetId')..' (supplied '..(kind=='Product' and 'productId' or 'assetId')..' was less than 0)',0) end
            end
        end
        local equip_bool=equip==nil and true or (equip==true)
        local currency_wire=currency_wire_name(currency)
        local token=guid()
        if ctx.server() then
            pending[token]={service=service,player=player,kind=kind,id=id,equip=equip_bool,currency=currency}
            if ctx.peer() then
                if kind=='Asset' or kind=='Product' then
                    ctx.send(service,'prompt',token,player,kind,id,equip_bool,currency_wire)
                else
                    ctx.send(service,'prompt',token,player,kind,id)
                end
                return
            end
        end
        local_prompt(service,token,player,kind,id,equip_bool,currency)
    end
end
function module.methods.PromptVIPServerPurchase(service,player)
    if not (ctx.fast_flag and ctx.fast_flag('EnablePromptVIPServerPurchase')) then
        error('MarketplaceService:PromptVIPServerPurchase() API is not yet released.',0)
    end
    if not ctx.isplayer(player) then
        error('MarketplaceService:PromptVIPServerPurchase(): player should be of type Player.',0)
    end
    local is_srv=ctx.server()
    local is_cli=is_client_ctx()
    if not is_srv and not is_cli then
        error('MarketplaceService:PromptVIPServerPurchase() can only be called from a server Script or a LocalScript.',0)
    end
    if is_cli and not is_srv and not is_local_player(player) then
        log_warn('MarketplaceService:PromptVIPServerPurchase(): called from a local script, but not called on a local player. Local scripts can only prompt the local player.')
        return
    end
    local token=guid()
    if is_srv then
        pending[token]={service=service,player=player,kind='VIPServer',id=0}
        if ctx.peer() then ctx.send(service,'prompt',token,player,'VIPServer',0);return end
    end
    local_prompt(service,token,player,'VIPServer',0)
end
function module.methods.PromptRobuxTransferAsync(service,sender,receiverUserId,amount)
    if not (ctx.fast_flag and ctx.fast_flag('EnablePromptRobuxTransfer')) then
        error('PromptRobuxTransferAsync is not enabled',0)
    end
    if not ctx.isplayer(sender) then
        error('First argument to PromptRobuxTransferAsync must be a Player',0)
    end
    local recv=tonumber(receiverUserId)
    if not recv or recv<=0 or recv~=math.floor(recv) then
        error('receiverUserId must be a positive integer',0)
    end
    local amt=tonumber(amount)
    if not amt or amt<=0 or amt~=math.floor(amt) then
        error('amount must be a positive integer',0)
    end
    if not ctx.server() then
        error('Can only call PromptRobuxTransferAsync from Script with RunContext = Server',0)
    end
    log_warn('PromptRobuxTransferAsync is running in Studio mode and will optimistically succeed. Once published, certain amount values or transfers may be rejected. To learn more about these limitations, visit https://create.roblox.com/docs/reference/engine/classes/MarketplaceService#PromptRobuxTransferAsync.')
    local transfer_id='RTX-'..guid()
    enqueue_transfer_receipt(service,'RobuxTransferSender',sender.UserId,transfer_id,amt)
    enqueue_transfer_receipt(service,'RobuxTransferReceiver',recv,transfer_id,amt)
    return transfer_id
end
function module.methods.PromptCommerceProductPurchase(service,player,commerceProductId)
    if player==nil then error('PromptCommerceProductPurchase: player is null',0) end
    if not ctx.isplayer(player) then error('PromptCommerceProductPurchase: player is null',0) end
    if not valid_commerce_id(commerceProductId) then error('Invalid commerceProductId',0) end
    local is_srv=ctx.server()
    local is_cli=is_client_ctx()
    if not is_srv and not is_cli then
        error('Error calling PromptCommerceProductPurchase',0)
    end
    if is_cli and not is_srv and not is_local_player(player) then
        error('Can only call PromptCommerceProductPurchase from LocalScript on the local player',0)
    end
    local token=guid()
    if is_srv then
        pending[token]={service=service,player=player,kind='Commerce',id=commerceProductId}
        if ctx.peer() then ctx.send(service,'prompt',token,player,'Commerce',commerceProductId);return end
    end
    local_prompt(service,token,player,'Commerce',commerceProductId)
end
function module.methods.SignalPromptCommerceProductPurchaseFinished(service,productId,didTryPurchase,checkoutSessionId)
    if not valid_commerce_id(productId) then error('Invalid commerceProductId',0) end
    local p=ctx.player and ctx.player() or game:GetService('Players').LocalPlayer
    ctx.fire(service,'PromptCommerceProductPurchaseFinished',p,productId)
end
return module
"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn premium_routes_to_plus_and_mock_completion_has_native_arguments() -> mlua::Result<()> {
        let lua=Lua::new();lua.globals().set("source",SOURCE)?;
        lua.load(r#"
local log={};local seq=0;local player={UserId=123};local server=false;local current
local products={products={{periodType='Month',localizedPriceDisplayString='$4.99',productKey={id='PLUS-1'},eligibleOffers={{offerType='FreeTrial',freeTrialOffer={duration=1,periodType='Week'}}}}}}
local ctx={server=function()return server end,peer=function()return false end,isplayer=function(p)return p==player end,islocal=function(p)return p==player end,
 guid=function()seq+=1;return tostring(seq)end,schedule=function(f)f()end,
 metadata=function(kind)assert(kind=='RobloxSubscription');return products end,
 mock_subscription=function(p)p.HasRobloxSubscription=true end,
 present=function(request,phase,close,confirm)current={request=request,close=close,confirm=confirm};assert(phase=='prompt')end,
 fire=function(_,name,...)table.insert(log,{name=name,args=table.pack(...)})end}
local module=assert(loadstring(source))(ctx)
module.methods.PromptPremiumPurchase({},player)
assert(current.request.kind=='RobloxSubscription' and current.request.id=='PLUS-1')
assert(current.request.trial=='1 week' and current.request.display_price=='1 week free, then $4.99/month')
current.close();current.close()
assert(#log==1 and log[1].name=='PromptRobloxSubscriptionPurchaseFinished')
assert(log[1].args.n==2 and log[1].args[1]==player and log[1].args[2]==false)
-- The active Studio mock flag takes an immediate local completion path. This
-- is exercised only in the mock VM; no native offer was ever accepted.
module.methods.PromptRobloxSubscriptionPurchase({},player)
current.confirm();current.close()
assert(#log==2 and log[2].args.n==2 and log[2].args[2]==true)
products={products={}};module.methods.PromptPremiumPurchase({},player)
assert(current.request.error and current.request.already);current.close()
assert(#log==3 and log[3].args[2]==false)
server=true;products={products={{periodType='Month',productKey={id='PLUS-2'}}}}
module.methods.PromptPremiumPurchase({},player);current.confirm()
assert(#log==4 and log[4].args[1]==player and log[4].args[2]==true)
"#).exec()
    }
    #[test]
    fn bound_receipts_filter_prioritize_and_disconnect() -> mlua::Result<()> {
        let lua = Lua::new();
        lua.globals().set("purchase_source", SOURCE)?;
        lua.load(r#"
local log={};local seq=0;local player={UserId=123};local service={}
local ctx={server=function()return true end,peer=function()return false end,isplayer=function()return true end,
 receipt_name=function(x)return x end,guid=function()seq+=1;return tostring(seq)end,place=function()return 10000000000008 end,
 robux='Robux',receipt_type='DeveloperProduct',granted='PurchaseGranted',processed='Processed',not_processed='NotProcessedYet',
 metadata=function()return {Name='Test',PriceInRobux=7}end,present=function()end,schedule=function(f)f()end,
 fire=function()end,callback=function()return function()error('legacy callback should not run')end end,
 connection=function(fn)local c={Connected=true};function c:Disconnect()if self.Connected then self.Connected=false;fn()end end;return c end}
local p=assert(loadstring(purchase_source))(ctx)
local exact=p.methods.BindReceiptHandler(service,'DeveloperProduct',function(r)table.insert(log,{'specific',r.ProductId});return 'Processed' end,{7})
p.methods.BindReceiptHandler(service,'DeveloperProduct',function(r)table.insert(log,{'catchall',r.ProductId});return 'Processed' end,{})
local ok,err=pcall(p.methods.BindReceiptHandler,service,'DeveloperProduct',function()end,{7});assert(not ok and err:find('a handler is already registered',1,true))
p.methods.PromptProductPurchase(service,player,7);p.confirm('1');p.close('1')
assert(#log==1 and log[1][1]=='specific')
exact:Disconnect();assert(not exact.Connected)
p.methods.PromptProductPurchase(service,player,7);p.confirm('3');p.close('3')
assert(#log==2 and log[2][1]=='catchall')
p.methods.BindReceiptHandler(service,'DeveloperProduct',function()return 'Processed'end,{7})
local ok,err=pcall(p.methods.BindReceiptHandler,service,'RobuxTransferSender',function()end,{1});assert(not ok and err:find('filters are not supported',1,true))
"#).exec()
    }
    #[test]
    fn receipt_connection_disconnects_once() -> mlua::Result<()> {
        let lua = Lua::new();
        lua.load("calls=0").exec()?;
        let f: mlua::Function = lua.load("return function()calls+=1 end").eval()?;
        lua.globals().set(
            "connection",
            connection(&lua, f)?,
        )?;
        lua.load("assert(connection.Connected);connection:Disconnect();connection:Disconnect();assert(not connection.Connected and calls==1 and tostring(connection)=='Connection')").exec()
    }
    #[test]
    fn peer_purchase_orders_receipt_before_completion_and_rejects_wrong_sender() -> mlua::Result<()>
    {
        let lua = Lua::new();
        lua.globals().set("purchase_source", SOURCE)?;
        lua.load(r#"
local log={};local player={UserId=123};local impostor={UserId=456};local service={};local seq=0
local server,client
local function context(is_server)
 return {server=function()return is_server end,peer=function()return true end,isplayer=function(p)return p==player end,
 service=function()return service end,guid=function()seq+=1;return tostring(seq)end,place=function()return 10000000000008 end,robux='Robux',receipt_type='DeveloperProduct',granted='PurchaseGranted',
 metadata=function()return {Name='Test',PriceInRobux=7}end,present=function()end,schedule=function(f)f()end,
 fire=function(_,event,who,id,success)table.insert(log,{is_server and 'server' or 'client',event,who,id,success})end,
 callback=function()return function(r)table.insert(log,{'receipt',r})end end,
 send=function(_,...)if is_server then client.receive(service,nil,...)else server.receive(service,player,...)end end}
end
server=assert(loadstring(purchase_source))(context(true));client=assert(loadstring(purchase_source))(context(false))
server.methods.PromptProductPurchase(service,player,7)
server.receive(service,impostor,'purchase','1',7)
assert(#log==0)
client.confirm('1');client.confirm('1')
assert(#log==1 and log[1][1]=='receipt' and log[1][2].CurrencySpent==7)
client.close('1');client.close('1')
assert(#log==3 and log[2][1]=='client' and log[3][1]=='server')
assert(log[2][2]=='PromptProductPurchaseFinished' and log[2][3]==123 and log[2][5]==true)
"#).exec()
    }
    #[test]
    fn cancellation_is_once_and_product_receipt_precedes_finished() -> mlua::Result<()> {
        let lua = Lua::new();
        let ctx:Table=lua.load(r#"local log={};local n=0
return {server=function()return true end,peer=function()return false end,isplayer=function()return true end,
 guid=function()n+=1;return tostring(n)end,place=function()return 10000000000008 end,robux='Robux',receipt_type='DeveloperProduct',granted='PurchaseGranted',
 metadata=function()return {Name='Test product',PriceInRobux=7}end,present=function()end,
 schedule=function(f)f()end,fire=function(_,event,who,id,success)table.insert(log,{event,who,id,success})end,
 callback=function()return function(receipt)table.insert(log,{'receipt',receipt})end end,log=log}"#).eval()?;
        let module: Table = lua.load(SOURCE).call(ctx.clone())?;
        lua.globals().set("probe", module)?;
        lua.globals().set("ctx", ctx)?;
        lua.load(r#"local player={UserId=123};local service={}
probe.methods.PromptProductPurchase(service,player,7)
probe.close('1');probe.close('1')
assert(#ctx.log==1)
assert(ctx.log[1][1]=='PromptProductPurchaseFinished' and ctx.log[1][2]==123 and ctx.log[1][4]==false)
probe.methods.PromptProductPurchase(service,player,7)
probe.confirm('2');probe.confirm('2')
assert(ctx.log[2][1]=='receipt')
local r=ctx.log[2][2];assert(r.CurrencySpent==7 and r.ReceiptType=='DeveloperProduct');assert(r.ProductId==7 and r.PlayerId==123 and r.PlaceIdWherePurchased==10000000000008 and r.CurrencyType=='Robux')
probe.close('2')
assert(ctx.log[3][1]=='PromptProductPurchaseFinished' and ctx.log[3][4]==true)
"#).exec()
    }

    #[test]
    fn prompt_validation_equip_currency_guest_and_client_other_player_parity() -> mlua::Result<()> {
        let lua = Lua::new();
        crate::ltypes::install(&lua, &lua.globals())?;
        lua.globals().set("source", SOURCE)?;
        lua.load(r#"
local fired={};local warns={};local seq=0;local server=false;local has_app=true
local p1={UserId=101};local p2={UserId=202};local guest={UserId=-1}
local old_typeof=typeof
typeof=function(v)
    if v==p1 or v==p2 or v==guest then return 'Instance' end
    return old_typeof(v)
end
local svc={}
local ctx={
    server=function() return server end,
    client=function() return not server end,
    peer=function() return false end,
    isplayer=function(v) return v==p1 or v==p2 or v==guest end,
    islocal=function(v) return v==p1 end,
    has_purchase_prompt_app=function() return has_app end,
    guid=function() seq+=1; return tostring(seq) end,
    schedule=function(f) f() end,
    warn=function(m) table.insert(warns,m) end,
    fire=function(_,ev,...) table.insert(fired,{ev=ev,args=table.pack(...)}) end,
}
local m=assert(loadstring(source))(ctx)

-- PromptPurchase & PromptProductPurchase optional 3rd/4th args default (true, Default) and forward explicitly
m.methods.PromptPurchase(svc,p1,55)
assert(#fired==1 and fired[1].ev=='PromptPurchaseRequestedV2')
assert(fired[1].args[1]==p1 and fired[1].args[2]==55 and fired[1].args[3]==true and fired[1].args[4]==Enum.CurrencyType.Default)

m.methods.PromptPurchase(svc,p1,56,false,Enum.CurrencyType.Robux)
assert(#fired==2 and fired[2].args[3]==false and fired[2].args[4]==Enum.CurrencyType.Robux)

m.methods.PromptProductPurchase(svc,p1,77)
assert(#fired==3 and fired[3].ev=='PromptProductPurchaseRequested')
assert(fired[3].args[1]==p1 and fired[3].args[2]==77 and fired[3].args[3]==true and fired[3].args[4]==Enum.CurrencyType.Default)

m.methods.PromptProductPurchase(svc,p1,78,false,Enum.CurrencyType.Tix)
assert(#fired==4 and fired[4].args[3]==false and fired[4].args[4]==Enum.CurrencyType.Tix)

-- Guest players (UserId <= 0) allowed on Purchase / Product / GamePass, warned+ignored on Bundle
server=true
m.methods.PromptPurchase(svc,guest,10)
m.methods.PromptProductPurchase(svc,guest,11)
m.methods.PromptGamePassPurchase(svc,guest,12)
assert(#fired==7 and #warns==0)
m.methods.PromptBundlePurchase(svc,guest,13)
assert(#fired==7 and #warns==1 and warns[1]=='MarketplaceService:PromptBundlePurchase() was called on a guest, please use this call only on players with an account.')

-- Client-on-other-player warnings & early returns
server=false
warns={}
m.methods.PromptPurchase(svc,p2,10)
assert(warns[1]=='MarketplaceService:PromptPurchase called from a local script, but not called on a local player. Local scripts can only prompt the local player.')
m.methods.PromptGamePassPurchase(svc,p2,12)
assert(warns[2]=='MarketplaceService:PromptGamePassPurchase was called from a local script, but was not called on the local player. Local scripts can only call this function on the local player.')
m.methods.PromptBundlePurchase(svc,p2,13)
assert(warns[3]=='MarketplaceService:PromptBundlePurchase: called from a local script, but not called on a local player. Local scripts can only prompt the local player.')
assert(#fired==7)

-- PromptSubscriptionPurchase exact regex + client-on-other-player error
local ok,e=pcall(m.methods.PromptSubscriptionPurchase,svc,p1,'')
assert(not ok and e=='Missing SubscriptionId',tostring(e))
for _,bad in {'bad','TOOLONG-1','EXP-12345678901234567890','EXP-abc','123-456'} do
    local ok2,e2=pcall(m.methods.PromptSubscriptionPurchase,svc,p1,bad)
    assert(not ok2 and e2=='Invalid SubscriptionId',bad..': '..tostring(e2))
end
local ok3,e3=pcall(m.methods.PromptSubscriptionPurchase,svc,p2,'EXP-123')
assert(not ok3 and e3=='Can only call PromptSubscriptionPurchase from LocalScript on the local player',tostring(e3))
m.methods.PromptSubscriptionPurchase(svc,p1,'RBP-99')
assert(#fired==8 and fired[8].ev=='PromptSubscriptionPurchaseRequested' and fired[8].args[1]=='RBP-99')
"#).exec()
    }

    #[test]
    fn studio_dialog_third_party_sales_and_ownership_tracking() -> mlua::Result<()> {
        let lua = Lua::new();
        crate::ltypes::install(&lua, &lua.globals())?;
        lua.globals().set("source", SOURCE)?;
        lua.load(r#"
local owned={};local events={};local shown={};local seq=0;local allow_3p=true
local p={UserId=42};local svc={}
local ctx={
    server=function() return true end,
    client=function() return false end,
    peer=function() return false end,
    isplayer=function(v) return v==p end,
    guid=function() seq+=1; return tostring(seq) end,
    schedule=function(f) f() end,
    third_party_sales_allowed=function() return allow_3p end,
    creator_id=function() return 100 end,
    game_id=function() return 500 end,
    owned=function(kind,uid,id) owned[kind..':'..uid..':'..id]=true end,
    metadata=function(kind,id)
        if id==999 then return {Name='Foreign Item',PriceInRobux=50,IsForSale=true,Creator={CreatorTargetId=777}} end
        return {Name='Own '..kind,PriceInRobux=25,IsForSale=true,Creator={CreatorTargetId=100}}
    end,
    present=function(req,phase,close,confirm)
        table.insert(shown,{req=req,phase=phase,close=close,confirm=confirm})
    end,
    fire=function(_,ev,...) table.insert(events,{ev=ev,args=table.pack(...)}) end,
}
local m=assert(loadstring(source))(ctx)

-- Asset purchase marks owned:Asset:42:10
m.methods.PromptPurchase(svc,p,10)
assert(not shown[#shown].req.error and shown[#shown].req.price==25)
shown[#shown].confirm();shown[#shown].close()
assert(owned['Asset:42:10']==true)

-- GamePass purchase marks owned:GamePass:42:20
m.methods.PromptGamePassPurchase(svc,p,20)
shown[#shown].confirm();shown[#shown].close()
assert(owned['GamePass:42:20']==true)

-- Bundle purchase marks owned:Bundle:42:30
m.methods.PromptBundlePurchase(svc,p,30)
shown[#shown].confirm();shown[#shown].close()
assert(owned['Bundle:42:30']==true)

-- Third-party sales disabled blocks foreign creator item
allow_3p=false
m.methods.PromptPurchase(svc,p,999)
assert(shown[#shown].req.error==true)
assert(shown[#shown].req.message=='This item cannot be purchased because third-party sales are not allowed in this experience.')
shown[#shown].close()
"#).exec()
    }

    #[test]
    fn receipt_channel_dedup_retry_and_robux_transfer_parity() -> mlua::Result<()> {
        let lua = Lua::new();
        crate::ltypes::install(&lua, &lua.globals())?;
        lua.globals().set("source", SOURCE)?;
        lua.load(r#"
local seq=0;local place_id=12345;local errs={};local warns={};local jobs={};local server=true
local p={UserId=11};local svc={}
local legacy_calls=0;local legacy_fail=true;local last_receipt
local flags={EnablePromptRobuxTransfer=false}
local ctx={
    server=function() return server end,
    client=function() return not server end,
    peer=function() return false end,
    isplayer=function(v) return v==p end,
    fast_flag=function(name) return flags[name]==true end,
    guid=function() seq+=1; return 'G'..tostring(seq) end,
    place=function() return place_id end,
    schedule=function(f) table.insert(jobs,f) end,
    log_error=function(msg) table.insert(errs,msg) end,
    warn=function(msg) table.insert(warns,msg) end,
    metadata=function() return {Name='Coins',PriceInRobux=50} end,
    present=function() end,
    fire=function() end,
    callback=function()
        return function(r)
            legacy_calls+=1
            last_receipt=r
            if legacy_fail then error('boom',0) end
            return Enum.ProductPurchaseDecision.PurchaseGranted
        end
    end,
    connection=function(fn) local c={Connected=true}; function c:Disconnect() if self.Connected then self.Connected=false; fn() end end; return c end,
}
local m=assert(loadstring(source))(ctx)

-- 1. ProductPurchaseChannel = InExperience when PlaceId > 0, in_flight dedup, and retry after error
m.methods.PromptProductPurchase(svc,p,7)
assert(#jobs==1); table.remove(jobs,1)() -- pump metadata
m.confirm('G1') -- queues receipt G2 and schedules job (in_flight['G2'] == true)
assert(#jobs==1)
-- Duplicate dispatch while in-flight logs exact error and skips
m.dispatch_receipt('G2')
assert(#errs==1 and errs[1]=='ReceiptId G2 already being processed.')
assert(#jobs==1)
-- First run errors, releasing running/in_flight so retry works
local ok_err=pcall(table.remove(jobs,1))
assert(not ok_err and legacy_calls==1)
assert(last_receipt.ProductPurchaseChannel==Enum.ProductPurchaseChannel.InExperience)
-- Retry now succeeds
legacy_fail=false
m.dispatch_receipt('G2')
assert(#jobs==1)
table.remove(jobs,1)()
assert(legacy_calls==2)
-- Already granted, so dispatching again does nothing
m.dispatch_receipt('G2')
assert(#jobs==0)
m.close('G1')

-- PlaceId == 0 -> ExperienceDetailsPage
place_id=0
m.methods.PromptProductPurchase(svc,p,8)
table.remove(jobs,1)()
m.confirm('G3')
table.remove(jobs,1)()
assert(last_receipt.ProductPurchaseChannel==Enum.ProductPurchaseChannel.ExperienceDetailsPage)
m.close('G3')

-- 2. PromptRobuxTransferAsync flag off vs on + transfer receipts
local ok,e=pcall(m.methods.PromptRobuxTransferAsync,svc,p,99,10)
assert(not ok and e=='PromptRobuxTransferAsync is not enabled',tostring(e))

flags.EnablePromptRobuxTransfer=true
local ok1,e1=pcall(m.methods.PromptRobuxTransferAsync,svc,nil,99,10)
assert(not ok1 and e1=='First argument to PromptRobuxTransferAsync must be a Player',tostring(e1))
local ok2,e2=pcall(m.methods.PromptRobuxTransferAsync,svc,p,0,10)
assert(not ok2 and e2=='receiverUserId must be a positive integer',tostring(e2))
local ok3,e3=pcall(m.methods.PromptRobuxTransferAsync,svc,p,99,0)
assert(not ok3 and e3=='amount must be a positive integer',tostring(e3))
server=false
local ok4,e4=pcall(m.methods.PromptRobuxTransferAsync,svc,p,99,10)
assert(not ok4 and e4=='Can only call PromptRobuxTransferAsync from Script with RunContext = Server',tostring(e4))
server=true

-- Auto-approves transfer receipts when no transfer handler is bound (does not invoke legacy ProcessReceipt!)
local before_legacy=legacy_calls
local tx1=m.methods.PromptRobuxTransferAsync(svc,p,99,25)
assert(string.sub(tx1,1,4)=='RTX-' and #jobs==0 and legacy_calls==before_legacy)
assert(#warns==1 and string.find(warns[1],'PromptRobuxTransferAsync is running in Studio mode',1,true))

-- Bound RobuxTransferSender + RobuxTransferReceiver receive TransferRequestId without ProductId
local sender_rec,recv_rec
local c1=m.methods.BindReceiptHandler(svc,Enum.ReceiptType.RobuxTransferSender,function(r) sender_rec=r; return Enum.ReceiptDecision.Processed end)
local c2=m.methods.BindReceiptHandler(svc,Enum.ReceiptType.RobuxTransferReceiver,function(r) recv_rec=r; return Enum.ReceiptDecision.Processed end)
local tx2=m.methods.PromptRobuxTransferAsync(svc,p,99,40)
assert(#jobs==2)
while #jobs>0 do table.remove(jobs,1)() end
assert(sender_rec.TransferRequestId==tx2 and sender_rec.ProductId==nil and sender_rec.PlayerId==11 and sender_rec.CurrencySpent==40 and sender_rec.ReceiptType==Enum.ReceiptType.RobuxTransferSender)
assert(recv_rec.TransferRequestId==tx2 and recv_rec.ProductId==nil and recv_rec.PlayerId==99 and recv_rec.CurrencySpent==40 and recv_rec.ReceiptType==Enum.ReceiptType.RobuxTransferReceiver)
c1:Disconnect(); c2:Disconnect()
"#).exec()
    }

    #[test]
    fn vip_server_and_commerce_prompt_parity() -> mlua::Result<()> {
        let lua = Lua::new();
        crate::ltypes::install(&lua, &lua.globals())?;
        lua.globals().set("source", SOURCE)?;
        lua.load(r#"
local seq=0;local server=true;local client=false;local has_app=false;local warns={};local fired={};local shown={}
local flags={EnablePromptVIPServerPurchase=false}
local p1={UserId=1};local p2={UserId=2};local svc={};local csvc={}
local ctx={
    server=function() return server end,
    client=function() return client end,
    peer=function() return false end,
    isplayer=function(v) return v==p1 or v==p2 end,
    islocal=function(v) return v==p1 end,
    player=function() return p1 end,
    fast_flag=function(name) return flags[name]==true end,
    has_purchase_prompt_app=function() return has_app end,
    guid=function() seq+=1; return tostring(seq) end,
    schedule=function(f) f() end,
    warn=function(msg) table.insert(warns,msg) end,
    fire=function(s,ev,...) table.insert(fired,{svc=s,ev=ev,args=table.pack(...)}) end,
    present=function(req,phase,close,confirm) table.insert(shown,{req=req,phase=phase,close=close,confirm=confirm}) end,
    metadata=function(kind,id) return {Name=kind..'-'..tostring(id),DisplayPrice='$9.99',IsForSale=true} end,
}
local m=assert(loadstring(source))(ctx)

-- PromptVIPServerPurchase flag OFF fails BEFORE player check
local ok,e=pcall(m.methods.PromptVIPServerPurchase,svc,nil)
assert(not ok and e=='MarketplaceService:PromptVIPServerPurchase() API is not yet released.',tostring(e))

-- PromptVIPServerPurchase flag ON validates player & context
flags.EnablePromptVIPServerPurchase=true
local ok1,e1=pcall(m.methods.PromptVIPServerPurchase,svc,nil)
assert(not ok1 and e1=='MarketplaceService:PromptVIPServerPurchase(): player should be of type Player.',tostring(e1))
server=false;client=false
local ok2,e2=pcall(m.methods.PromptVIPServerPurchase,svc,p1)
assert(not ok2 and e2=='MarketplaceService:PromptVIPServerPurchase() can only be called from a server Script or a LocalScript.',tostring(e2))
client=true
m.methods.PromptVIPServerPurchase(svc,p2)
assert(#warns==1 and warns[1]=='MarketplaceService:PromptVIPServerPurchase(): called from a local script, but not called on a local player. Local scripts can only prompt the local player.')
m.methods.PromptVIPServerPurchase(svc,p1)
assert(#shown==1 and shown[1].req.kind=='VIPServer')
shown[1].close()

-- CommerceService:PromptCommerceProductPurchase (NO fast flag gate!)
local okc1,ec1=pcall(m.methods.PromptCommerceProductPurchase,csvc,nil,'COM-123')
assert(not okc1 and ec1=='PromptCommerceProductPurchase: player is null',tostring(ec1))
local okc2,ec2=pcall(m.methods.PromptCommerceProductPurchase,csvc,p1,'BAD-123')
assert(not okc2 and ec2=='Invalid commerceProductId',tostring(ec2))
local okc3,ec3=pcall(m.methods.PromptCommerceProductPurchase,csvc,p2,'COM-123')
assert(not okc3 and ec3=='Can only call PromptCommerceProductPurchase from LocalScript on the local player',tostring(ec3))
server=false;client=false
local okc4,ec4=pcall(m.methods.PromptCommerceProductPurchase,csvc,p1,'COM-123')
assert(not okc4 and ec4=='Error calling PromptCommerceProductPurchase',tostring(ec4))

-- Valid Commerce prompt fires PromptCommerceProductPurchaseFinished on close
server=false;client=true
m.methods.PromptCommerceProductPurchase(csvc,p1,'COM-12345')
assert(#shown==2 and shown[2].req.kind=='Commerce' and shown[2].req.id=='COM-12345')
shown[2].close()
assert(#fired==1 and fired[1].svc==csvc and fired[1].ev=='PromptCommerceProductPurchaseFinished' and fired[1].args[1]==p1 and fired[1].args[2]=='COM-12345')

-- SignalPromptCommerceProductPurchaseFinished validates id and fires finished
local okc5,ec5=pcall(m.methods.SignalPromptCommerceProductPurchaseFinished,csvc,'invalid',true)
assert(not okc5 and ec5=='Invalid commerceProductId',tostring(ec5))
m.methods.SignalPromptCommerceProductPurchaseFinished(csvc,'12345',true,'sess-1')
assert(#fired==2 and fired[2].ev=='PromptCommerceProductPurchaseFinished' and fired[2].args[1]==p1 and fired[2].args[2]=='12345')
"#).exec()
    }
}
