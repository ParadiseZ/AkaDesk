package top.akadesk.app.ui.home

import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.*
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import top.akadesk.app.controller.*
import java.util.UUID

@Composable
internal fun MappingProfiles(c:ControllerCoordinator,onClose:()->Unit,onEdit:()->Unit) {
    val context=LocalContext.current;val scope=rememberCoroutineScope()
    var error by remember {mutableStateOf<String?>(null)}
    var name by remember {mutableStateOf("")}
    var rename by remember {mutableStateOf<String?>(null)}
    var creating by remember {mutableStateOf(false)}
    var deleting by remember {mutableStateOf<String?>(null)}
    var export by remember {mutableStateOf("")}
    var busy by remember {mutableStateOf(false)}
    val importer=rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) {uri->if(uri!=null) scope.launch {
        busy=true
        try {
            val raw=withContext(Dispatchers.IO) {context.contentResolver.openInputStream(uri)?.use {input->
                val output=java.io.ByteArrayOutputStream();val buffer=ByteArray(4096)
                while(output.size()<=65536) {val read=input.read(buffer,0,minOf(buffer.size,65537-output.size()));if(read<0) break;output.write(buffer,0,read)}
                require(output.size()<=65536);output.toString("UTF-8")
            } ?: error("无法读取文件")}
            c.importInputProfile(raw);error=null
        } catch(_:Exception) {error="导入失败，请检查方案格式、大小和方案数量"} finally {busy=false}
    }}
    val exporter=rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/json")) {uri->if(uri!=null) scope.launch {
        busy=true
        try {withContext(Dispatchers.IO) {context.contentResolver.openOutputStream(uri,"w")?.use {it.write(export.toByteArray())} ?: error("无法保存")};error=null}
        catch(_:Exception) {error="导出失败，请重新选择保存位置"} finally {busy=false}
    }}
    BackHandler(onBack=onClose)
    Surface(Modifier.fillMaxSize().testTag("mapping-profiles")) {
        Column(Modifier.displayCutoutPadding().padding(12.dp),verticalArrangement=Arrangement.spacedBy(10.dp)) {
            Row(Modifier.fillMaxWidth(),verticalAlignment=Alignment.CenterVertically) {
                Text("操控方案",Modifier.weight(1f),style=MaterialTheme.typography.titleLarge)
                TextButton(enabled=!busy,onClick={importer.launch(arrayOf("application/json","text/plain","application/octet-stream"))}) {Text("导入")}
                Button(enabled=!busy,onClick={creating=true;name=""}) {Text("新建")}
                IconButton(onClick=onClose,modifier=Modifier.testTag("mapping-profiles-close")) {Icon(Icons.Outlined.Close,"关闭操控方案")}
            }
            LazyVerticalGrid(columns=GridCells.Fixed(4),modifier=Modifier.weight(1f).testTag("mapping-profile-grid"),
                horizontalArrangement=Arrangement.spacedBy(10.dp),verticalArrangement=Arrangement.spacedBy(10.dp)) {
                item(span={GridItemSpan(maxLineSpan)}) {Text("我的方案",style=MaterialTheme.typography.titleMedium)}
                items(c.inputProfileNames,key={it}) {profile->
                    val selected=c.selectedInputProfile==profile
                    Surface(shape=RoundedCornerShape(8.dp),color=if(selected) Color(0xFF293D65) else MaterialTheme.colorScheme.surfaceVariant,
                        border=BorderStroke(1.dp,if(selected) MaterialTheme.colorScheme.primary else Color(0xFF565B65)),modifier=Modifier.testTag("mapping-profile-$profile")) {
                        Row(Modifier.fillMaxWidth().heightIn(min=44.dp).clickable {c.selectInputProfile(profile)}.padding(horizontal=8.dp,vertical=4.dp),verticalAlignment=Alignment.CenterVertically) {
                            Text(profile,Modifier.weight(1f),maxLines=2,overflow=TextOverflow.Ellipsis,style=MaterialTheme.typography.bodyMedium)
                            var menu by remember(profile) {mutableStateOf(false)}
                            Box {
                                IconButton(onClick={menu=true},modifier=Modifier.size(32.dp).testTag("mapping-profile-actions-$profile")) {Icon(Icons.Outlined.MoreVert,"方案操作",Modifier.size(18.dp))}
                                DropdownMenu(menu,onDismissRequest={menu=false},modifier=Modifier.width(128.dp).testTag("mapping-profile-menu")) {
                                    ProfileMenuItem("编辑",Icons.Outlined.Edit) {menu=false;c.selectInputProfile(profile);onEdit()}
                                    ProfileMenuItem("重命名",Icons.Outlined.DriveFileRenameOutline) {menu=false;rename=profile;name=profile}
                                    ProfileMenuItem("复制",Icons.Outlined.ContentCopy,enabled=!busy) {menu=false;runCatching {c.copyInputProfile(profile)}.onFailure {error="复制失败或方案已达到上限"}}
                                    ProfileMenuItem("导出",Icons.Outlined.FileUpload,enabled=!busy) {menu=false;export=c.exportInputProfile(profile);exporter.launch("$profile.akadesk.json")}
                                    ProfileMenuItem("删除",Icons.Outlined.DeleteOutline,enabled=c.inputProfileNames.size>1) {menu=false;deleting=profile}
                                }
                            }
                        }
                    }
                }
            item(span={GridItemSpan(maxLineSpan)}) {Text("本地预设",style=MaterialTheme.typography.titleMedium)}
            item(span={GridItemSpan(maxLineSpan)}) {Row(horizontalArrangement=Arrangement.spacedBy(8.dp)) {
                TextButton(onClick={if(c.createInputProfile("键盘预设 ${System.currentTimeMillis()%100000}")) {c.saveInputShortcuts(InputKeys.defaults());onEdit()} else error="无法新建方案"}) {Text("常用键盘")}
                TextButton(onClick={if(c.createInputProfile("方向预设 ${System.currentTimeMillis()%100000}")) {c.saveInputShortcuts(listOf(0x57,0x41,0x53,0x44).map {InputShortcut(UUID.randomUUID().toString(),InputKeys.catalog[it]!!,it)});onEdit()} else error="无法新建方案"}) {Text("WASD 方向键")}
            }}
            error?.let {message->item(span={GridItemSpan(maxLineSpan)}) {Text(message,color=MaterialTheme.colorScheme.error)}}
            }
        }
    }
    if(creating || rename!=null) AlertDialog(onDismissRequest={creating=false;rename=null},title={Text(if(creating) "新建方案" else "重命名方案")},text={OutlinedTextField(name,onValueChange={name=it.take(32)},label={Text("方案名称")},singleLine=true)},
        confirmButton={TextButton(onClick={val ok=if(creating) c.createInputProfile(name) else c.renameInputProfile(rename!!,name);if(ok) {val edit=creating;creating=false;rename=null;error=null;if(edit) onEdit()} else error="名称无效、重复或方案数量已达上限"}) {Text("确定")}},
        dismissButton={TextButton(onClick={creating=false;rename=null}) {Text("取消")}})
    deleting?.let {profile->AlertDialog(onDismissRequest={deleting=null},title={Text("删除方案？")},text={Text("删除“$profile”及其按键、位置和视角配置")},confirmButton={TextButton(onClick={if(!c.deleteInputProfile(profile)) error="删除失败";deleting=null}) {Text("删除")}},dismissButton={TextButton(onClick={deleting=null}) {Text("取消")}})}
}

@Composable private fun ProfileMenuItem(title:String,icon:ImageVector,enabled:Boolean=true,onClick:()->Unit) {
    DropdownMenuItem(text={Text(title,fontSize=12.sp)},leadingIcon={Icon(icon,null,Modifier.size(18.dp))},
        onClick=onClick,enabled=enabled,modifier=Modifier.width(128.dp).height(36.dp),contentPadding=PaddingValues(horizontal=10.dp))
}

@Composable
internal fun MappingEditorSurface(initial:MappingDraft,defaultSize:Int,defaultOpacity:Float,onSave:(MappingDraft)->Boolean,onClose:()->Unit) {
    CompositionLocalProvider(LocalMinimumInteractiveComponentSize provides 32.dp) {
    var draft by remember(initial.originalName) {mutableStateOf(initial)}
    var selected by remember {mutableStateOf<String?>(null)}
    var picker by remember {mutableStateOf<Int?>(null)}
    var pickerActions by remember {mutableStateOf<List<MappingAction>>(emptyList())}
    var view by remember {mutableStateOf(false)}
    var exit by remember {mutableStateOf(false)}
    var clear by remember {mutableStateOf(false)}
    var naming by remember {mutableStateOf(false)}
    var namingKey by remember {mutableStateOf(false)}
    var editorExpanded by remember {mutableStateOf(true)}
    var error by remember {mutableStateOf<String?>(null)}
    var area by remember {mutableStateOf(IntSize.Zero)}
    val density=LocalDensity.current
    val binding=draft.bindings.firstOrNull {it.id==selected}
    fun change(value:InputShortcut) {draft=draft.copy(bindings=draft.bindings.map {if(it.id==value.id) value else it})}
    fun leave() {if(draft!=initial) exit=true else onClose()}
    fun newPicker(combo:Boolean) {if(draft.bindings.size>=30) {error="最多保存 30 个映射";return};selected=null;pickerActions=emptyList();picker=if(combo) 2 else 1}
    BackHandler {when {picker!=null->picker=null;view->view=false;else->leave()}}
    Box(Modifier.fillMaxSize().onSizeChanged {area=it}.testTag("mapping-editor")) {
        draft.bindings.forEachIndexed {index,key->
            val position=draft.positions[key.id] ?: InputKeys.defaultPosition(index,draft.bindings.size)
            val size=(key.size ?: defaultSize).dp;val px=with(density) {size.toPx()}
            val availableW=(area.width-px).coerceAtLeast(1f);val availableH=(area.height-px).coerceAtLeast(1f)
            Box(Modifier.offset {IntOffset((position.first*availableW).toInt(),(position.second*availableH).toInt())}.size(size).clip(CircleShape)
                .background(Color(0xFF303744).copy(alpha=key.opacity ?: defaultOpacity)).border(if(selected==key.id) 2.dp else 1.dp,if(selected==key.id) Color(0xFF477CFF) else Color.LightGray,CircleShape)
                .testTag("mapping-edit-${key.id}").clickable {selected=key.id}
                .pointerInput(key.id,area,size) {detectDragGestures(onDragStart={selected=key.id}) {point,delta->
                    point.consume();val current=draft.positions[key.id] ?: position
                    draft=draft.copy(positions=draft.positions+(key.id to ((current.first+delta.x/availableW).coerceIn(0f,1f) to (current.second+delta.y/availableH).coerceIn(0f,1f))))
                }},contentAlignment=Alignment.Center) {MappingKeyLabel(key.label,key.size ?: defaultSize)}
        }
        Column(Modifier.align(Alignment.TopCenter).fillMaxWidth().testTag("mapping-properties"),horizontalAlignment=Alignment.CenterHorizontally) {
            if(editorExpanded) {
            Surface(color=Color(0xB334424D)) {
                Row(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.displayCutout.only(WindowInsetsSides.End + WindowInsetsSides.Top))
                    .height(46.dp).padding(horizontal=24.dp).testTag("mapping-toolbar"),
                    verticalAlignment=Alignment.CenterVertically,horizontalArrangement=Arrangement.spacedBy(8.dp)) {
                    MappingToolbarButton(draft.name,Icons.Outlined.Edit,"重命名方案",Modifier.widthIn(max=130.dp),onClick={naming=true},trailingIcon=true)
                    Box(Modifier.weight(1f),contentAlignment=Alignment.CenterEnd) {
                        Row(Modifier.horizontalScroll(rememberScrollState()),horizontalArrangement=Arrangement.spacedBy(8.dp)) {
                            MappingToolbarButton("单个按键",Icons.Outlined.Add,"＋ 单个按键",onClick={newPicker(false)})
                            MappingToolbarButton("组合键",Icons.Outlined.Add,"＋ 组合键",onClick={newPicker(true)})
                            MappingToolbarButton("3D 视角控制",Icons.Outlined.CenterFocusStrong,onClick={view=true})
                        }
                    }
                    VerticalDivider(Modifier.height(28.dp),color=Color.White.copy(alpha=.2f))
                    MappingToolbarButton("清空",onClick={clear=true})
                    MappingToolbarButton("取消",onClick=::leave)
                    MappingToolbarButton("保存方案",primary=true,onClick={if(onSave(draft)) onClose() else error="保存失败，请检查名称、按键与视角配置"})
                }
            }
            if(binding!=null) {
                    HorizontalDivider(color=Color.White.copy(alpha=.2f))
                    MappingBindingProperties(binding,defaultSize,defaultOpacity,::change,
                        onRename={namingKey=true},
                        onChooseKey={pickerActions=binding.effectiveActions();picker=if(pickerActions.size>1) 2 else 1},
                        onDelete={draft=draft.copy(bindings=draft.bindings.filterNot {it.id==binding.id},positions=draft.positions-binding.id);selected=null})
            }
            error?.let {Text(it,color=MaterialTheme.colorScheme.error,modifier=Modifier.background(Color(0xCC262930)).padding(4.dp))}
            }
            Surface(shape=RoundedCornerShape(bottomStart=10.dp,bottomEnd=10.dp),color=Color(0xB334424D),contentColor=Color.White) {
                Box(Modifier.width(64.dp).height(22.dp).clickable {editorExpanded=!editorExpanded},contentAlignment=Alignment.Center) {
                    Icon(if(editorExpanded) Icons.Outlined.KeyboardDoubleArrowUp else Icons.Outlined.KeyboardDoubleArrowDown,
                        if(editorExpanded) "收起编辑面板" else "展开编辑面板",Modifier.size(22.dp))
                }
            }
        }
        if(picker!=null) MappingActionPicker(picker==2,pickerActions,onClose={picker=null}) {actions->
            val existing=draft.bindings.firstOrNull {it.id==selected}
            val value=(existing ?: InputShortcut(UUID.randomUUID().toString(),actions.joinToString("+") {it.label()}.take(32),0x0d)).copy(actions=actions,
                behavior=if(actions.any {it.kind==MappingActionKind.Wheel}) MappingBehavior.Tap else existing?.behavior ?: MappingBehavior.Hold)
            if(existing==null) draft=draft.copy(bindings=draft.bindings+value,positions=draft.positions+(value.id to (.5f to .5f))) else change(value)
            selected=value.id;editorExpanded=true;picker=null
        }
        if(view) MappingViewEditor(draft.view,onClose={view=false},onChange={draft=draft.copy(view=it)})
    }
    if(exit) AlertDialog(onDismissRequest={exit=false},title={Text("退出编辑？")},text={Text("尚未保存的按键、位置和配置将被丢弃")},confirmButton={TextButton(onClick=onClose) {Text("放弃更改")}},dismissButton={TextButton(onClick={exit=false}) {Text("继续编辑")}})
    if(clear) AlertDialog(onDismissRequest={clear=false},title={Text("清空当前草稿？")},confirmButton={TextButton(onClick={draft=draft.copy(bindings=emptyList(),positions=emptyMap());selected=null;clear=false}) {Text("清空")}},dismissButton={TextButton(onClick={clear=false}) {Text("取消")}})
    if(naming) AlertDialog(onDismissRequest={naming=false},title={Text("方案名称")},text={OutlinedTextField(draft.name,onValueChange={draft=draft.copy(name=it.take(32))},singleLine=true)},confirmButton={TextButton(onClick={naming=false}) {Text("确定")}})
    if(namingKey && binding!=null) AlertDialog(onDismissRequest={namingKey=false},title={Text("按键名称")},
        text={OutlinedTextField(binding.label,onValueChange={change(binding.copy(label=it.take(32)))},singleLine=true,modifier=Modifier.testTag("mapping-key-name"))},
        confirmButton={TextButton(onClick={namingKey=false}) {Text("确定")}})
    }
}

@Composable private fun MappingToolbarButton(title:String,icon:ImageVector?=null,description:String=title,modifier:Modifier=Modifier,
    primary:Boolean=false,trailingIcon:Boolean=false,onClick:()->Unit) {
    Button(onClick=onClick,modifier=modifier.height(34.dp),shape=RoundedCornerShape(4.dp),contentPadding=PaddingValues(horizontal=10.dp,vertical=0.dp),
        colors=ButtonDefaults.buttonColors(containerColor=if(primary) MaterialTheme.colorScheme.primary else Color(0xFF303740),contentColor=Color.White)) {
        if(icon!=null && !trailingIcon) {Icon(icon,description,Modifier.size(18.dp));Spacer(Modifier.width(5.dp))}
        Text(title,fontSize=12.sp,maxLines=1,overflow=TextOverflow.Ellipsis)
        if(icon!=null && trailingIcon) {Spacer(Modifier.width(8.dp));Icon(icon,description,Modifier.size(16.dp))}
    }
}

@Composable private fun MappingBindingProperties(binding:InputShortcut,defaultSize:Int,defaultOpacity:Float,onChange:(InputShortcut)->Unit,
    onRename:()->Unit,onChooseKey:()->Unit,onDelete:()->Unit) {
    Surface(color=Color(0x9934424D),contentColor=Color.White) {
        BoxWithConstraints(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.displayCutout.only(WindowInsetsSides.End + WindowInsetsSides.Top))
            .padding(horizontal=24.dp,vertical=6.dp).testTag("mapping-binding-properties")) {
            val wide=maxWidth>=600.dp
            val name:@Composable ()->Unit={Column(Modifier.width(88.dp),horizontalAlignment=Alignment.Start) {
                MappingToolbarButton(binding.label,Icons.Outlined.Edit,"编辑按键名称",Modifier.fillMaxWidth(),trailingIcon=true,onClick=onRename)
                TextButton(onClick=onChooseKey,modifier=Modifier.height(30.dp),contentPadding=PaddingValues(horizontal=4.dp,vertical=0.dp)) {
                    Text(binding.chordLabel(),fontSize=10.sp,maxLines=1,overflow=TextOverflow.Ellipsis)
                }
            }}
            val controls:@Composable ()->Unit={Column(verticalArrangement=Arrangement.spacedBy(2.dp)) {
                Row(Modifier.fillMaxWidth().height(34.dp).testTag("mapping-sliders"),verticalAlignment=Alignment.CenterVertically,
                    horizontalArrangement=Arrangement.spacedBy(6.dp)) {
                    Text("按键大小",fontSize=11.sp)
                    CompactRemoteSlider((binding.size ?: defaultSize).toFloat(),onValueChange={onChange(binding.copy(size=it.toInt()))},valueRange=16f..100f,modifier=Modifier.weight(1f))
                    Text("${binding.size ?: defaultSize}",Modifier.width(24.dp),fontSize=11.sp)
                    Spacer(Modifier.width(16.dp))
                    Text("不透明度",fontSize=11.sp)
                    CompactRemoteSlider(binding.opacity ?: defaultOpacity,onValueChange={onChange(binding.copy(opacity=it))},valueRange=.1f..1f,modifier=Modifier.weight(1f))
                    Text("${((binding.opacity ?: defaultOpacity)*100).toInt()}%",Modifier.width(34.dp),fontSize=11.sp)
                }
                Row(Modifier.fillMaxWidth().height(32.dp).horizontalScroll(rememberScrollState()),verticalAlignment=Alignment.CenterVertically,
                    horizontalArrangement=Arrangement.spacedBy(10.dp)) {
                    Text("按下后",fontSize=11.sp)
                    MappingBehavior.entries.forEach {mode->
                        val enabled=mode!=MappingBehavior.Toggle || binding.effectiveActions().none {it.kind==MappingActionKind.Wheel}
                        Row(Modifier.clickable(enabled=enabled) {onChange(binding.copy(behavior=mode))},verticalAlignment=Alignment.CenterVertically,
                            horizontalArrangement=Arrangement.spacedBy(4.dp)) {
                            RadioButton(binding.behavior==mode,onClick=null,enabled=enabled,modifier=Modifier.size(16.dp))
                            Text(mode.title,fontSize=11.sp,color=if(enabled) Color.White else Color.Gray)
                        }
                    }
                }
            }}
            val delete:@Composable ()->Unit={Button(onClick=onDelete,modifier=Modifier.size(width=52.dp,height=32.dp),shape=RoundedCornerShape(4.dp),
                contentPadding=PaddingValues(0.dp),colors=ButtonDefaults.buttonColors(containerColor=Color(0xFF303740))) {
                Icon(Icons.Outlined.DeleteOutline,"删除按键",Modifier.size(22.dp),tint=Color(0xFFFF424A))
            }}
            if(wide) Row(Modifier.fillMaxWidth(),verticalAlignment=Alignment.Top,horizontalArrangement=Arrangement.spacedBy(24.dp)) {
                name()
                Box(Modifier.weight(1f).widthIn(max=620.dp)) {controls()}
                delete()
            } else Column(verticalArrangement=Arrangement.spacedBy(4.dp)) {
                Row(Modifier.fillMaxWidth(),horizontalArrangement=Arrangement.SpaceBetween) {name();delete()}
                controls()
            }
        }
    }
}

@Composable internal fun MappingActionPicker(combo:Boolean,initial:List<MappingAction>,onClose:()->Unit,onSave:(List<MappingAction>)->Unit) {
    var actions by remember {mutableStateOf(initial)}
    var category by remember {mutableIntStateOf(0)}
    val choose:(MappingAction)->Unit={action->
        if(!combo) onSave(listOf(action))
        else actions=if(action in actions) actions-action else if(actions.size<4) actions+action else actions
    }
    val allowed:(MappingAction)->Boolean={ !combo || it in actions || actions.size<4 }
    Surface(Modifier.fillMaxSize().testTag("mapping-key-picker"),color=KeyboardColors.background,contentColor=KeyboardColors.text) {
        BoxWithConstraints(Modifier.fillMaxSize()) {
        val previewHeight=(maxHeight*.19f).coerceIn(42.dp,80.dp)
        val pickerWidth=maxWidth
        Column(Modifier.fillMaxSize()) {
            Box(Modifier.fillMaxWidth().height(44.dp)) {
                IconButton(onClick=onClose,modifier=Modifier.align(Alignment.CenterStart)) {Icon(Icons.Outlined.ChevronLeft,"返回编辑")}
                Row(Modifier.align(Alignment.Center).padding(start=48.dp,end=if(combo) 176.dp else 48.dp),verticalAlignment=Alignment.CenterVertically) {
                    FittedKeyText(buildAnnotatedString {
                        append("点击下方按键 ")
                        withStyle(SpanStyle(color=KeyboardColors.accent)) {append(if(combo) "添加2~4个对应按键" else "添加对应按键")}
                        append(if(combo) " 添加组合键" else " 到主屏")
                    },maxSize=15)
                }
                if(combo) Row(Modifier.align(Alignment.CenterEnd).padding(end=10.dp),horizontalArrangement=Arrangement.spacedBy(12.dp)) {
                    KeyboardKey("清空",Modifier.width(72.dp).height(30.dp).testTag("picker-clear"),onClick={actions=emptyList()})
                    KeyboardKey("保存",Modifier.width(72.dp).height(30.dp).testTag("picker-save"),enabled=actions.size in 2..4,onClick={onSave(actions)})
                }
            }
            Row(Modifier.fillMaxWidth().height(previewHeight).background(KeyboardColors.header),
                horizontalArrangement=Arrangement.Center,verticalAlignment=Alignment.CenterVertically) {
                if(combo) {
                    val slotCount=(actions.size+1).coerceIn(2,4)
                    val slotWidth=((pickerWidth-44.dp*(slotCount-1))/slotCount).coerceIn(40.dp,70.dp)
                    repeat(slotCount) {index->
                        if(index>0) Text("＋",Modifier.padding(horizontal=10.dp),color=KeyboardColors.text,fontSize=22.sp)
                        val action=actions.getOrNull(index)
                        Box(Modifier.width(slotWidth).height(44.dp).clip(RoundedCornerShape(10.dp))
                            .background(KeyboardColors.key)
                            .drawBehind {if(index==actions.size) drawRoundRect(KeyboardColors.accent,
                                cornerRadius=androidx.compose.ui.geometry.CornerRadius(10.dp.toPx()),
                                style=Stroke(1.dp.toPx(),pathEffect=PathEffect.dashPathEffect(floatArrayOf(4.dp.toPx(),4.dp.toPx()))))}
                            .clickable(enabled=action!=null) {if(action!=null) actions=actions-action}
                            .testTag("picker-slot-$index").padding(4.dp),contentAlignment=Alignment.Center) {
                            FittedKeyText(action?.label() ?: "请添加",maxSize=16)
                        }
                    }
                }
            }
            Row(Modifier.fillMaxWidth().height(46.dp).background(Color(0xFF29282E)),horizontalArrangement=Arrangement.spacedBy(32.dp)) {
                (if(combo) listOf("主键盘","鼠标按键") else listOf("主键盘","鼠标按键与轮盘","功能键")).forEachIndexed {index,label->
                    Column(Modifier.widthIn(min=82.dp).fillMaxHeight().clickable {category=index}.padding(horizontal=12.dp),
                        verticalArrangement=Arrangement.SpaceBetween,horizontalAlignment=Alignment.CenterHorizontally) {
                        Spacer(Modifier.height(3.dp))
                        Text(label,color=if(category==index) KeyboardColors.accent else Color.Gray,fontSize=13.sp)
                        Box(Modifier.fillMaxWidth().height(2.dp).background(if(category==index) KeyboardColors.accent else Color.Transparent))
                    }
                }
            }
            Box(Modifier.weight(1f).fillMaxWidth().padding(8.dp)) {
                when(category) {
                    0->MappingKeyboard(Modifier.fillMaxSize(),if(combo) actions.toSet() else emptySet(),allowed,choose)
                    else->{
                        val choices=if(category==1) (1..3).map {MappingAction(MappingActionKind.Mouse,it)}+
                            listOf(MappingAction(MappingActionKind.Wheel,1),MappingAction(MappingActionKind.Wheel,-1))
                        else InputKeys.catalog.keys.filter {it in 0x70..0x87 || it in listOf(0x1b,0x09,0x14,0x2c,0x91,0x13,0x5d)}.map {MappingAction(MappingActionKind.Key,it)}
                        Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()),verticalArrangement=Arrangement.spacedBy(8.dp)) {
                            choices.chunked(8).forEach {row->Row(Modifier.fillMaxWidth(),horizontalArrangement=Arrangement.spacedBy(8.dp)) {
                                row.forEach {action->KeyboardKey(action.label(),Modifier.weight(1f).height(44.dp),allowed(action),combo && action in actions,onClick={choose(action)})}
                            }}
                        }
                    }
                }
            }
        }
        }
    }
}

@Composable private fun MappingViewEditor(value:MappingViewControl,onClose:()->Unit,onChange:(MappingViewControl)->Unit) {
    Surface(Modifier.fillMaxSize()) {Column(Modifier.padding(16.dp).verticalScroll(rememberScrollState()),verticalArrangement=Arrangement.spacedBy(8.dp)) {
        Row(verticalAlignment=Alignment.CenterVertically) {TextButton(onClick=onClose) {Text("返回编辑")};Text("3D 视角控制",style=MaterialTheme.typography.titleLarge)}
        ToggleRow("开启 3D 视角控制",value.enabled) {onChange(value.copy(enabled=it))}
        Row(Modifier.horizontalScroll(rememberScrollState())) {ViewTrigger.entries.forEach {trigger->FilterChip(selected=value.trigger==trigger,onClick={onChange(value.copy(trigger=trigger))},label={Text(trigger.title)})}}
        ToggleRow("仅右半屏控制",value.rightHalf) {onChange(value.copy(rightHalf=it))}
        Text("X 轴灵敏度：${value.sensitivityX}");Slider(value.sensitivityX,onValueChange={onChange(value.copy(sensitivityX=it))},valueRange=.1f..3f)
        Text("Y 轴灵敏度：${value.sensitivityY}");Slider(value.sensitivityY,onValueChange={onChange(value.copy(sensitivityY=it))},valueRange=.1f..3f)
        ToggleRow("拖动视角时隐藏未按下的映射按键",value.hideButtons) {onChange(value.copy(hideButtons=it))}
        ToggleRow("关闭画面双击",value.disableDoubleTap) {onChange(value.copy(disableDoubleTap=it))}
        Text("通过相对鼠标移动控制视角；游戏需支持相对鼠标输入。配置随当前方案保存，编辑期间不向电脑发送操作。",style=MaterialTheme.typography.bodySmall)
    }}
}
