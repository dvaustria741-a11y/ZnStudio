//! BulkPurchaseApp validation, Studio mock modal, and result boundary.
//! Matches Roblox Studio's bulk purchase flow and
//! BulkPurchaseApp CoreScript (useBulkPurchaseRequestListenerEffect,
//! getItemResultsFromResponse, lineItemToStatus, getCommonItemStatus,
//! selectResultItems/selectRobuxSpent).
use super::*;

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let ctx = lua.create_table()?;
    ctx.set(
        "server",
        lua.create_function(|lua, ()| Ok(world(lua)?.side == Side::Server))?,
    )?;
    ctx.set(
        "peer",
        lua.create_function(|lua, ()| Ok(world(lua)?.has_peer))?,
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
        "enum_name",
        lua.create_function(|_, (v, expected): (Value, String)| {
            Ok(opt_ud::<LEnumItem>(&v)
                .filter(|item| item.enum_type == expected)
                .map(|item| item.name))
        })?,
    )?;
    ctx.set(
        "owned",
        lua.create_function(|lua, (kind, user, id): (String, i64, i64)| {
            if matches!(kind.as_str(), "Asset" | "Bundle" | "GamePass") && id > 0 {
                state(lua)?.raw_set(format!("owned:{kind}:{user}:{id}"), true)?;
            }
            Ok(())
        })?,
    )?;
    ctx.set(
        "warn",
        lua.create_function(|lua, text: String| {
            world(lua)?.output.push((Level::Warn, text));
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
    ctx.set(
        "send",
        lua.globals().get::<mlua::Function>("__ws_send")?,
    )?;
    let module: Table = lua
        .load(SOURCE)
        .set_name("=rustudio.web_social.bulk")
        .call(ctx)?;
    let methods: Table = module.get("methods")?;
    let target: Table = lua.globals().get("__rs_lua_methods")?;
    for entry in methods.pairs::<String, mlua::Function>() {
        let (k, v) = entry?;
        target.set(k, v)?;
    }
    lua.set_named_registry_value("web_social.bulk", module)
}

pub const SOURCE: &str = r#"
local ctx=...;local module={methods={}};local active;local serial=0
local function enum(t,n)return ctx.enum and ctx.enum(t,n)or Enum[t][n]end
local function enum_name(v,expected)
    if ctx.enum_name then return ctx.enum_name(v,expected) end
    if typeof(v)=='EnumItem' and tostring(v.EnumType)==expected then return v.Name end
    return nil
end
local function local_player()
    return ctx.player and ctx.player() or game:GetService('Players').LocalPlayer
end
local function log_warn(msg)
    if ctx.warn then ctx.warn(msg) else warn(msg) end
end
local function schedule(fn)
    if ctx.schedule then ctx.schedule(fn) else task.spawn(fn) end
end
local reasons={INSUFFICIENT_ROBUX='InsufficientRobux',QUOTA_EXCEEDED='QuotaExceeded',NOT_FOR_SALE='NotForSale',NOT_AVAILABLE_FOR_PURCHASER='NotAvailableForPurchaser',PRICE_MISMATCH='PriceMismatch',SOLD_OUT='SoldOut',PURCHASER_IS_SELLER='PurchaserIsSeller',QUANTITY_LIMIT_EXCEEDED='QuantityLimitExceeded',ALREADY_OWNED='AlreadyOwned',INSUFFICIENT_MEMBERSHIP='InsufficientMembership',PURCHASE_PLACE_INVALID='PlaceInvalid'}
function module.normalise(items)
    local out={}
    for _,item in items do
        local copy={}
        for _,key in {'id','name','description','priceRobux','type','ownedCount','quantityLimitPerUser','isLimited','discountInformation','purchaseOptions'}do copy[key]=item[key]end
        copy.purchasableState=item.purchaseableState=='Purchaseable'and'Purchasable'or item.purchaseableState
        table.insert(out,copy)
    end
    return out
end
function module.line_status(line)
    -- SUCCEEDED wins even if an errorReason accompanies it.
    return enum('MarketplaceItemPurchaseStatus',line.status=='SUCCEEDED'and'Success'or reasons[line.errorReason]or'SystemError')
end
function module.statuses(response,items)
    local groups=response.fulfillmentGroups
    local lines=groups and groups[1]and groups[1].lineItems or{}
    local out={};local index=0
    for _,item in items do
        if item.purchasableState=='Purchasable'then
            index+=1
            if lines[index]then out[item.id]=module.line_status(lines[index])end
        end
    end
    return out
end
function module.common(statuses)
    local common
    for _,status in statuses do
        if common~=nil and common~=status then return nil end
        if common==nil then common=status end
    end
    return common
end
function module.view(statuses)
    local common=module.common(statuses)
    if common==nil then return'PartialSuccess'end
    if common==enum('MarketplaceItemPurchaseStatus','Success')then return'Success'end
    return'Error'
end
function module.results(items,statuses)
    local out={RobuxSpent=0,Items={}}
    for _,item in items do
        local status=statuses[item.id]or enum('MarketplaceItemPurchaseStatus','SystemError')
        table.insert(out.Items,{id=item.id,type=enum('MarketplaceProductType',item.type),status=status})
        if statuses[item.id]==enum('MarketplaceItemPurchaseStatus','Success')then out.RobuxSpent+=(tonumber(item.priceRobux) or 0) end
    end
    return out
end
function module.dismiss_status(view)
    return enum('MarketplaceBulkPurchasePromptStatus',view=='Request'and'Aborted'or view=='Error'and'Error'or'Completed')
end

local function destroy_gui(req)
    if req.gui then req.gui:Destroy();req.gui=nil end
end
function module.close(token)
    if not active or active.token~=token or active.closed then return end
    local req=active;req.closed=true;active=nil;destroy_gui(req)
    local status=enum('MarketplaceBulkPurchasePromptStatus','Aborted')
    local results=module.results(req.items,{})
    ctx.fire(req.service,'PromptBulkPurchaseFinished',req.player,status,results)
end
function module.confirm(token)
    if not active or active.token~=token or active.closed then return end
    local req=active;req.closed=true;active=nil;destroy_gui(req)
    local statuses={}
    local ok_status=enum('MarketplaceItemPurchaseStatus','Success')
    for _,item in req.items do
        statuses[item.id]=ok_status
        local numeric=tonumber(item.id)
        if numeric and numeric>0 and ctx.owned then
            local kind=item.type=='AvatarBundle'and'Bundle'or'Asset'
            ctx.owned(kind,req.player.UserId,math.floor(numeric))
        end
    end
    local status=enum('MarketplaceBulkPurchasePromptStatus','Completed')
    local results=module.results(req.items,statuses)
    ctx.fire(req.service,'PromptBulkPurchaseFinished',req.player,status,results)
end
local function render(req)
    if ctx.present then
        return ctx.present(req,function()module.close(req.token)end,function()module.confirm(req.token)end)
    end
    local gui=Instance.new('ScreenGui');gui.Name='BulkPurchasePrompt';gui.ResetOnSpawn=false;gui.DisplayOrder=1000;req.gui=gui
    local frame=Instance.new('Frame');frame.Name='BulkPromptFrame';frame.Size=UDim2.fromOffset(460,340);frame.Position=UDim2.new(.5,-230,.5,-170);frame.BackgroundColor3=Color3.fromRGB(35,37,39);frame.Parent=gui
    local title=Instance.new('TextLabel');title.Name='Title';title.Size=UDim2.new(1,-48,0,40);title.Position=UDim2.fromOffset(16,10);title.BackgroundTransparency=1;title.TextColor3=Color3.new(1,1,1);title.TextSize=22;title.Text='Buy '..tostring(#req.items)..' item'..(#req.items==1 and '' or 's');title.Parent=frame
    local close=Instance.new('TextButton');close.Name='CloseAffordance';close.Text='×';close.Size=UDim2.fromOffset(32,32);close.Position=UDim2.new(1,-40,0,8);close.Parent=frame
    close.Activated:Connect(function()module.close(req.token)end)
    local list=Instance.new('ScrollingFrame');list.Name='ItemList';list.Position=UDim2.fromOffset(16,56);list.Size=UDim2.new(1,-32,0,156);list.BackgroundTransparency=1;list.Parent=frame
    local total=0
    for i,item in req.items do
        local price=tonumber(item.priceRobux) or 0;total+=price
        local row=Instance.new('TextLabel');row.Name='Item'..i;row.BackgroundTransparency=1;row.Position=UDim2.fromOffset(0,(i-1)*28);row.Size=UDim2.new(1,0,0,26);row.TextColor3=Color3.new(1,1,1);row.TextSize=16;row.Text=(item.name or item.id)..' — '..(price>0 and ('R$ '..tostring(price)) or 'Free');row.Parent=list
    end
    list.CanvasSize=UDim2.fromOffset(0,#req.items*28)
    local total_lbl=Instance.new('TextLabel');total_lbl.Name='Price';total_lbl.BackgroundTransparency=1;total_lbl.Position=UDim2.fromOffset(16,216);total_lbl.Size=UDim2.new(1,-32,0,24);total_lbl.TextColor3=Color3.fromRGB(230,230,230);total_lbl.TextSize=16;total_lbl.Text=total>0 and ('Total: R$ '..tostring(total)) or 'Total: Free';total_lbl.Parent=frame
    local disclaimer=Instance.new('TextLabel');disclaimer.Name='TestPurchaseText';disclaimer.BackgroundTransparency=1;disclaimer.Position=UDim2.fromOffset(16,242);disclaimer.Size=UDim2.new(1,-32,0,34);disclaimer.TextColor3=Color3.fromRGB(190,190,190);disclaimer.TextSize=14;disclaimer.TextWrapped=true;disclaimer.Text='This is a test purchase. Your account will not be charged.';disclaimer.Parent=frame
    local cancel=Instance.new('TextButton');cancel.Name='Cancel';cancel.Modal=true;cancel.Size=UDim2.fromOffset(204,40);cancel.Position=UDim2.fromOffset(16,284);cancel.Text='Cancel';cancel.TextSize=18;cancel.Parent=frame
    local buy=Instance.new('TextButton');buy.Name='BuyAll';buy.Modal=true;buy.Size=UDim2.fromOffset(204,40);buy.Position=UDim2.fromOffset(240,284);buy.Text='Buy All';buy.TextSize=18;buy.Parent=frame
    cancel.Activated:Connect(function()module.close(req.token)end)
    buy.Activated:Connect(function()module.confirm(req.token)end)
    gui.Parent=req.player:FindFirstChild('PlayerGui') or game:GetService('CoreGui')
end
local function show_bulk(service,player,raw_items)
    if active then return end
    serial+=1
    local req={service=service,player=player,token=serial,items={}}
    active=req
    schedule(function()
        if active~=req or req.closed then return end
        local built={}
        for _,entry in raw_items do
            local name=entry.id;local price=0
            if ctx.metadata then
                local ok,info=pcall(ctx.metadata,entry.id,entry.type)
                if ok and type(info)=='table'then
                    name=info.Name or info.name or name
                    price=tonumber(info.PriceInRobux or info.priceRobux or info.price or 0) or 0
                end
            else
                local numeric=tonumber(entry.id)
                if numeric and numeric>0 then
                    local ok,info=pcall(function()
                        local kind=entry.type=='AvatarBundle'and Enum.InfoType.Bundle or Enum.InfoType.Asset
                        return game:GetService('MarketplaceService'):GetProductInfoAsync(math.floor(numeric),kind)
                    end)
                    if ok and type(info)=='table'then
                        name=info.Name or info.name or name
                        price=tonumber(info.PriceInRobux or info.priceRobux or info.price or 0) or 0
                    end
                end
            end
            table.insert(built,{id=entry.id,type=entry.type,name=name,priceRobux=price,purchasableState='Purchasable'})
        end
        if active~=req or req.closed then return end
        req.items=built
        render(req)
    end)
end

local BAD_ITEM='MarketplaceService.PromptBulkPurchase: Input contained a badly formed line item.'
local function validate_line_items(items)
    local out={}
    for i=1,#items do
        local item=items[i]
        if type(item)~='table' or next(item)==nil then
            error(string.format('%s Item %d is empty or not a table.',BAD_ITEM,i),0)
        end
        if type(item.Id)~='string' then
            error(string.format('%s Item %d does not have an "Id" field of type string.',BAD_ITEM,i),0)
        end
        local item_type=enum_name(item.Type,'MarketplaceProductType')
        if item_type~='AvatarAsset' and item_type~='AvatarBundle' then
            error(string.format('%s Item %d does not have a "Type" field of type Enum.MarketplaceProductType.',BAD_ITEM,i),0)
        end
        if item.PurchaseOptions~=nil then
            local opts=item.PurchaseOptions
            if type(opts)~='table' or #opts~=1 then
                local count=type(opts)=='table' and #opts or 0
                error(string.format('%s Item %d PurchaseOptions must contain exactly 1 entry, but %d were provided.',BAD_ITEM,i,count),0)
            end
            local opt=opts[1]
            if type(opt)~='table' then
                error(string.format('%s Item %d PurchaseOptions entry is not a table.',BAD_ITEM,i),0)
            end
            local opt_type=enum_name(opt.Type,'PurchaseOption')
            if opt_type~='TimedOption' and opt_type~='Permanent' then
                error(string.format('%s Item %d PurchaseOptions entry does not have a "Type" field of type Enum.PurchaseOption.',BAD_ITEM,i),0)
            end
            if opt_type=='TimedOption' then
                if item_type~='AvatarAsset' then
                    error(string.format('%s Item %d TimedOption is only supported for AvatarAsset items.',BAD_ITEM,i),0)
                end
                if opt.Value==nil then
                    error(string.format('%s Item %d TimedOption requires a "Value" field.',BAD_ITEM,i),0)
                end
                if type(opt.Value)~='number' or opt.Value<=0 or opt.Value~=math.floor(opt.Value) then
                    error(string.format('%s Item %d TimedOption Value must be a positive number of seconds.',BAD_ITEM,i),0)
                end
            elseif opt_type=='Permanent' then
                if opt.Value~=nil then
                    error(string.format('%s Item %d Permanent must not have a "Value" field.',BAD_ITEM,i),0)
                end
            end
        end
        table.insert(out,{id=item.Id,type=item_type})
    end
    return out
end

function module.methods.PromptBulkPurchase(service,player,items,options)
    if player==nil then return end
    if not ctx.isplayer(player) then
        if typeof(player)~='Instance' then error('Unable to cast value to Object',0) end
        return
    end
    if type(items)~='table' then error('Argument 2 missing or nil',2) end
    if #items>20 then error('MarketplaceService.PromptBulkPurchase: Exceeded the maximum of 20 line items',0) end
    if #items==0 then error('MarketplaceService.PromptBulkPurchase: 0 items in order',0) end
    if (tonumber(player.UserId) or 0)<=0 then
        log_warn('MarketplaceService.PromptBulkPurchase: Called on a guest, please use this call only on players with an account.')
        return
    end
    if not ctx.server() then
        log_warn('MarketplaceService.PromptBulkPurchase: Can only be called on the server.')
        return
    end
    local validated=validate_line_items(items)
    if ctx.peer() then
        ctx.send(service,'__bulk',player,validated)
        return
    end
    show_bulk(service,player,validated)
end

function module.methods.SignalPromptBulkPurchaseFinished(service,status,results)
    local p=local_player()
    if p then
        ctx.fire(service,'PromptBulkPurchaseFinished',p,status,results)
    end
end

function module.receive(service,sender,player,raw_items)
    if ctx.server() then return end
    local lp=local_player()
    if lp and player~=lp then return end
    local svc=ctx.service and ctx.service() or game:GetService('MarketplaceService')
    show_bulk(svc,player or lp,raw_items or {})
end

return module
"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_bulk_response_mapping_and_cancellation() -> mlua::Result<()> {
        let lua=mlua::Lua::new();
        let ctx=lua.create_table()?;
        ctx.set("enum",lua.create_function(|_,(kind,name):(String,String)|Ok(format!("{kind}.{name}")))?)?;
        lua.globals().set("bulk",lua.load(SOURCE).call::<mlua::Table>(ctx)?)?;
        lua.load(r#"
local data={
 {id='owned',type='AvatarAsset',priceRobux=500,purchaseableState='AlreadyOwned'},
 {id='a',type='AvatarAsset',priceRobux=10,purchaseableState='Purchaseable'},
 {id='b',type='AvatarBundle',priceRobux=20,purchaseableState='Purchaseable'},
 {id='unavailable',type='AvatarAsset',priceRobux=900,purchaseableState='NotForSale'},
}
local items=bulk.normalise(data)
assert(items[2].purchasableState=='Purchasable'and data[2].purchasableState==nil)
local cancelled=bulk.results(items,{})
assert(cancelled.RobuxSpent==0 and #cancelled.Items==4)
for _,item in cancelled.Items do assert(item.status=='MarketplaceItemPurchaseStatus.SystemError')end
assert(bulk.dismiss_status('Request')=='MarketplaceBulkPurchasePromptStatus.Aborted')
local response={fulfillmentGroups={{lineItems={
 {status='SUCCEEDED',errorReason='NOT_FOR_SALE'},
 {status='FAILED',errorReason='ALREADY_OWNED'},
}}, {lineItems={{status='SUCCEEDED'}}}}}
local statuses=bulk.statuses(response,items)
assert(statuses.a=='MarketplaceItemPurchaseStatus.Success')
assert(statuses.b=='MarketplaceItemPurchaseStatus.AlreadyOwned')
assert(statuses.owned==nil and statuses.unavailable==nil)
local result=bulk.results(items,statuses)
assert(result.RobuxSpent==10 and #result.Items==4)
assert(result.Items[1].id=='owned'and result.Items[3].type=='MarketplaceProductType.AvatarBundle')
assert(bulk.view(statuses)=='PartialSuccess')
assert(bulk.dismiss_status('PartialSuccess')=='MarketplaceBulkPurchasePromptStatus.Completed')
local successes=bulk.statuses({fulfillmentGroups={{lineItems={{status='SUCCEEDED'},{status='SUCCEEDED'}}}}},items)
assert(bulk.view(successes)=='Success'and bulk.results(items,successes).RobuxSpent==30)
assert(bulk.dismiss_status('Success')=='MarketplaceBulkPurchasePromptStatus.Completed')
assert(bulk.view({a='MarketplaceItemPurchaseStatus.SoldOut',b='MarketplaceItemPurchaseStatus.SoldOut'})=='Error')
assert(bulk.dismiss_status('Error')=='MarketplaceBulkPurchasePromptStatus.Error')
-- Current missing-fulfillment-groups handling yields an empty map, which has
-- no common status and therefore reaches PartialSuccess (not fake Success).
assert(next(bulk.statuses({},items))==nil and bulk.view({})=='PartialSuccess')
local truncated=bulk.statuses({fulfillmentGroups={{lineItems={{status='SUCCEEDED'}}}}},items)
assert(truncated.b==nil and bulk.results(items,truncated).Items[3].status=='MarketplaceItemPurchaseStatus.SystemError')
        "#).exec()
    }
    #[test]
    fn native_bulk_error_reason_matrix() -> mlua::Result<()> {
        let lua=mlua::Lua::new();let ctx=lua.create_table()?;
        ctx.set("enum",lua.create_function(|_,(_kind,name):(String,String)|Ok(name))?)?;
        lua.globals().set("bulk",lua.load(SOURCE).call::<mlua::Table>(ctx)?)?;
        lua.load(r#"
local expected={INSUFFICIENT_ROBUX='InsufficientRobux',QUOTA_EXCEEDED='QuotaExceeded',NOT_FOR_SALE='NotForSale',NOT_AVAILABLE_FOR_PURCHASER='NotAvailableForPurchaser',PRICE_MISMATCH='PriceMismatch',SOLD_OUT='SoldOut',PURCHASER_IS_SELLER='PurchaserIsSeller',QUANTITY_LIMIT_EXCEEDED='QuantityLimitExceeded',ALREADY_OWNED='AlreadyOwned',INSUFFICIENT_MEMBERSHIP='InsufficientMembership',PURCHASE_PLACE_INVALID='PlaceInvalid'}
for reason,status in expected do assert(bulk.line_status({status='FAILED',errorReason=reason})==status)end
assert(bulk.line_status({status='UNKNOWN',errorReason='NEW_REASON'})=='SystemError')
assert(bulk.line_status({})=='SystemError')
        "#).exec()
    }

    #[test]
    fn prompt_bulk_purchase_validation_matrix_and_modal_flow() -> mlua::Result<()> {
        let lua = mlua::Lua::new();
        crate::ltypes::install(&lua, &lua.globals())?;
        lua.globals().set("source", SOURCE)?;
        lua.load(r#"
local warns={};local fired={};local owned={};local shown={};local server=true
local p={UserId=123};local guest={UserId=0};local svc={}
local old_typeof=typeof
typeof=function(v) if v==p or v==guest then return 'Instance' end return old_typeof(v) end
local ctx={
    server=function() return server end,
    peer=function() return false end,
    isplayer=function(v) return v==p or v==guest end,
    player=function() return p end,
    schedule=function(f) f() end,
    warn=function(m) table.insert(warns,m) end,
    owned=function(kind,uid,id) owned[kind..':'..uid..':'..id]=true end,
    metadata=function(id,kind) return {Name=kind..' '..id,PriceInRobux=15} end,
    present=function(req,close,confirm) table.insert(shown,{req=req,close=close,confirm=confirm}) end,
    fire=function(_,ev,...) table.insert(fired,{ev=ev,args=table.pack(...)}) end,
}
local b=assert(loadstring(source))(ctx)
local mpt=Enum.MarketplaceProductType
local po=Enum.PurchaseOption
local P='MarketplaceService.PromptBulkPurchase: Input contained a badly formed line item.'

-- player == nil returns silently
assert(b.methods.PromptBulkPurchase(svc,nil,{})==nil and #warns==0 and #shown==0)

-- > 20 items & 0 items
local twenty_one={}
for i=1,21 do twenty_one[i]={Id=tostring(i),Type=mpt.AvatarAsset} end
local ok,e=pcall(b.methods.PromptBulkPurchase,svc,p,twenty_one)
assert(not ok and e=='MarketplaceService.PromptBulkPurchase: Exceeded the maximum of 20 line items',tostring(e))
local ok0,e0=pcall(b.methods.PromptBulkPurchase,svc,p,{})
assert(not ok0 and e0=='MarketplaceService.PromptBulkPurchase: 0 items in order',tostring(e0))

-- Guest player warns and returns
b.methods.PromptBulkPurchase(svc,guest,{{Id='10',Type=mpt.AvatarAsset}})
assert(#warns==1 and warns[1]=='MarketplaceService.PromptBulkPurchase: Called on a guest, please use this call only on players with an account.')

-- Client call warns and returns
server=false
b.methods.PromptBulkPurchase(svc,p,{{Id='10',Type=mpt.AvatarAsset}})
assert(#warns==2 and warns[2]=='MarketplaceService.PromptBulkPurchase: Can only be called on the server.')
server=true

-- Per-item validation matrix
local bad_cases={
    {{ {} }, P..' Item 1 is empty or not a table.'},
    {{ 'bad' }, P..' Item 1 is empty or not a table.'},
    {{ {Id=123,Type=mpt.AvatarAsset} }, P..' Item 1 does not have an "Id" field of type string.'},
    {{ {Id='1',Type='AvatarAsset'} }, P..' Item 1 does not have a "Type" field of type Enum.MarketplaceProductType.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={}} }, P..' Item 1 PurchaseOptions must contain exactly 1 entry, but 0 were provided.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={{Type=po.Permanent},{Type=po.Permanent}}} }, P..' Item 1 PurchaseOptions must contain exactly 1 entry, but 2 were provided.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={'bad'}} }, P..' Item 1 PurchaseOptions entry is not a table.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={{Type='Permanent'}}} }, P..' Item 1 PurchaseOptions entry does not have a "Type" field of type Enum.PurchaseOption.'},
    {{ {Id='1',Type=mpt.AvatarBundle,PurchaseOptions={{Type=po.TimedOption,Value=60}}} }, P..' Item 1 TimedOption is only supported for AvatarAsset items.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={{Type=po.TimedOption}}} }, P..' Item 1 TimedOption requires a "Value" field.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={{Type=po.TimedOption,Value=0}}} }, P..' Item 1 TimedOption Value must be a positive number of seconds.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={{Type=po.TimedOption,Value=1.5}}} }, P..' Item 1 TimedOption Value must be a positive number of seconds.'},
    {{ {Id='1',Type=mpt.AvatarAsset,PurchaseOptions={{Type=po.Permanent,Value=10}}} }, P..' Item 1 Permanent must not have a "Value" field.'},
}
for idx,case in bad_cases do
    local ok_i,err_i=pcall(b.methods.PromptBulkPurchase,svc,p,case[1])
    assert(not ok_i and err_i==case[2],'case '..idx..': got '..tostring(err_i))
end

-- Valid items -> confirm marks owned + fires Completed
b.methods.PromptBulkPurchase(svc,p,{
    {Id='100',Type=mpt.AvatarAsset,PurchaseOptions={{Type=po.TimedOption,Value=3600}}},
    {Id='200',Type=mpt.AvatarBundle,PurchaseOptions={{Type=po.Permanent}}},
})
assert(#shown==1 and #shown[1].req.items==2)
shown[1].confirm()
assert(owned['Asset:123:100']==true and owned['Bundle:123:200']==true)
assert(#fired==1 and fired[1].ev=='PromptBulkPurchaseFinished')
assert(fired[1].args[1]==p and fired[1].args[2]==Enum.MarketplaceBulkPurchasePromptStatus.Completed and fired[1].args[3].RobuxSpent==30 and #fired[1].args[3].Items==2)

-- Valid items -> cancel fires Aborted with RobuxSpent = 0
b.methods.PromptBulkPurchase(svc,p,{{Id='300',Type=mpt.AvatarAsset}})
assert(#shown==2)
shown[2].close()
assert(#fired==2 and fired[2].args[2]==Enum.MarketplaceBulkPurchasePromptStatus.Aborted and fired[2].args[3].RobuxSpent==0)

-- SignalPromptBulkPurchaseFinished fires event
b.methods.SignalPromptBulkPurchaseFinished(svc,Enum.MarketplaceBulkPurchasePromptStatus.Error,{RobuxSpent=0,Items={}})
assert(#fired==3 and fired[3].args[1]==p and fired[3].args[2]==Enum.MarketplaceBulkPurchasePromptStatus.Error)
        "#).exec()
    }

    #[test]
    fn bulk_purchase_finished_event_is_client_only_in_runtime() -> mlua::Result<()> {
        let srv = Runtime::new().map_err(rt_err)?;
        let mut sw = World::new(rustudio_core::doc::Document::new_place(), RunMode::Play);
        sw.side = Side::Server;
        srv.enter(sw);
        srv.bind_globals()?;
        srv.lua.load(r#"
local ms = game:GetService('MarketplaceService')
local ok, e = pcall(function() return ms.PromptBulkPurchaseFinished:Connect(function() end) end)
assert(not ok and tostring(e):find('MarketplaceService.PromptBulkPurchaseFinished can only be subscribed to from a local script', 1, true), tostring(e))
        "#).exec()?;
        srv.leave();

        let cli = Runtime::new().map_err(rt_err)?;
        let mut cw = World::new(rustudio_core::doc::Document::new_place(), RunMode::Play);
        cw.side = Side::Client;
        cli.enter(cw);
        cli.bind_globals()?;
        cli.lua.load(r#"
local ms = game:GetService('MarketplaceService')
local conn = ms.PromptBulkPurchaseFinished:Connect(function() end)
assert(conn.Connected)
conn:Disconnect()
        "#).exec()?;
        cli.leave();
        Ok(())
    }
}
