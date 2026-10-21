@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)
package top.akadesk.app.ui.home

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import top.akadesk.app.controller.*
import java.util.UUID

@Composable
fun InputMappingEditor(coordinator: ControllerCoordinator, onBack: () -> Unit, keyboardShortcuts: Boolean = false) {
    val values = if(keyboardShortcuts) coordinator.keyboardShortcuts else coordinator.inputShortcuts
    fun save(values: List<InputShortcut>) = if(keyboardShortcuts) coordinator.saveKeyboardShortcuts(values) else coordinator.saveInputShortcuts(values)
    var editing by remember { mutableStateOf<InputShortcut?>(null) }
    var label by rememberSaveable { mutableStateOf("") }
    var key by rememberSaveable { mutableIntStateOf(0x0d) }
    var ctrl by rememberSaveable { mutableStateOf(false) }
    var alt by rememberSaveable { mutableStateOf(false) }
    var shift by rememberSaveable { mutableStateOf(false) }
    var meta by rememberSaveable { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var newProfile by rememberSaveable { mutableStateOf("") }
    fun resetEditor() {
        editing = null
        label = ""
        key = 0x0d
        ctrl = false
        alt = false
        shift = false
        meta = false
        error = null
    }
    BackHandler(onBack=onBack)
    Column(Modifier.fillMaxSize().padding(16.dp).verticalScroll(rememberScrollState()), verticalArrangement=Arrangement.spacedBy(8.dp)) {
        Row(Modifier.fillMaxWidth(),horizontalArrangement=Arrangement.SpaceBetween) {
            TextButton(onClick=onBack) { Text("返回") }
            Text(if(keyboardShortcuts) "快捷键" else "按键映射", style=MaterialTheme.typography.titleLarge)
            TextButton(onClick={
                if (save(if(keyboardShortcuts) InputKeys.keyboardDefaults() else InputKeys.defaults())) resetEditor()
                else error="保存失败，请重试"
            }) { Text("重置") }
        }
        Text("保存常用按键或组合键，在远程键盘中点按发送。最多 30 个。")
        if(!keyboardShortcuts) {
        Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement=Arrangement.spacedBy(6.dp)) {
            coordinator.inputProfileNames.forEach { name ->
                FilterChip(selected=name==coordinator.selectedInputProfile, onClick={coordinator.selectInputProfile(name); resetEditor()}, label={Text(name)})
            }
        }
        Row(horizontalArrangement=Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(value=newProfile,onValueChange={newProfile=it.take(32)},label={Text("新方案名称")},singleLine=true,modifier=Modifier.weight(1f))
            TextButton(onClick={if(coordinator.createInputProfile(newProfile)) {newProfile=""; resetEditor()} else error="名称重复或已达到 20 个方案"},enabled=newProfile.isNotBlank()) {Text("创建")}
        }
        }
        values.forEach { value ->
            Row(Modifier.fillMaxWidth(),horizontalArrangement=Arrangement.SpaceBetween) {
                TextButton(onClick={ editing=value; label=value.label; key=value.key; ctrl=value.ctrl; alt=value.alt; shift=value.shift; meta=value.meta; error=null }) {
                    Text("${value.label} · ${value.chordLabel()}")
                }
                TextButton(onClick={
                    if (save(values.filterNot {it.id==value.id})) {
                        if (editing?.id == value.id) resetEditor()
                    } else error="保存失败，请重试"
                }) { Text("删除") }
            }
        }
        HorizontalDivider()
        Text(if(editing==null) "新增映射" else "编辑映射")
        OutlinedTextField(label={Text("名称")},value=label,onValueChange={label=it.take(32)},modifier=Modifier.fillMaxWidth(),singleLine=true)
        Box {
            OutlinedButton(onClick={menu=true}) { Text("按键：${InputKeys.catalog[key]}") }
            DropdownMenu(expanded=menu,onDismissRequest={menu=false}) {
                InputKeys.catalog.forEach { (code,name) -> DropdownMenuItem(text={Text(name)},onClick={key=code; menu=false}) }
            }
        }
        Row(Modifier.horizontalScroll(rememberScrollState())) {
            FilterChip(selected=ctrl,onClick={ctrl=!ctrl},label={Text("Ctrl")})
            Spacer(Modifier.width(8.dp)); FilterChip(selected=alt,onClick={alt=!alt},label={Text("Alt")})
            Spacer(Modifier.width(8.dp)); FilterChip(selected=shift,onClick={shift=!shift},label={Text("Shift")})
            Spacer(Modifier.width(8.dp)); FilterChip(selected=meta,onClick={meta=!meta},label={Text("Win")})
        }
        Row {
            Button(enabled=label.isNotBlank(),onClick={
                val next=InputShortcut(editing?.id ?: UUID.randomUUID().toString(),label.trim(),key,ctrl,alt,shift,meta)
                val updated = if (editing == null) values + next else values.map { if (it.id == next.id) next else it }
                if(save(updated)) resetEditor()
                else error=if(updated.size>30) "最多保存 30 个映射" else "保存失败，请重试"
            }) { Text("保存") }
            TextButton(onClick=::resetEditor) { Text("新增") }
        }
        error?.let { Text(it,color=MaterialTheme.colorScheme.error) }
    }
}

@Composable
fun RemoteKeyboardSheet(coordinator: ControllerCoordinator, onDismiss: () -> Unit) {
    DisposableEffect(coordinator) {
        coordinator.editingLocalInput=true
        coordinator.releaseRemoteInput()
        onDispose { coordinator.editingLocalInput=false; coordinator.releaseRemoteInput() }
    }
    ModalBottomSheet(onDismissRequest=onDismiss) {
        RemoteKeyboard(coordinator, onClose=onDismiss)
    }
}
