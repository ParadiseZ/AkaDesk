<script setup lang="ts">
import { computed, ref } from "vue";
import { Copy, EllipsisVertical, RefreshCcw, Radar, MonitorUp } from "lucide-vue-next";
import type { AcceptableValue } from "reka-ui";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useShellStore } from "@/stores/shell";
import type { DiscoveredDeviceView, HostSettingsInput, VerificationMode } from "@/types/shell";

const store = useShellStore();
const verificationOptions = [
  { value: "TEMPORARY_CODE", label: "临时" },
  { value: "CUSTOM_CODE", label: "自定义" },
  { value: "BOTH_CODES", label: "使用两种" },
] as const;
const hostIdentity = computed(() => store.snapshot?.hostOverview.identity);
const hostSettings = computed(() => store.hostSettings);
const selectedVerificationMode = computed(() => hostSettings.value?.verificationMode ?? "TEMPORARY_CODE");
const verificationModeLabel = computed(() => verificationOptions.find(option => option.value === selectedVerificationMode.value)?.label);
const verificationLabel = computed(() => !store.snapshot?.ready ? "--" : selectedVerificationMode.value === "CUSTOM_CODE"
  ? (hostSettings.value?.customVerificationCode ? "已设置自定义验证码" : "请先在设置中添加")
  : hostSettings.value?.temporaryVerificationCode);
const formattedLocalDeviceId = computed(() => (hostIdentity.value?.deviceId ?? "").replace(/(\d{3})(?=\d)/g, "$1 "));
const persistHostSettings = (patch: Partial<HostSettingsInput>) => store.updateHostSettings(patch);
function onAllowRemoteAssistanceChange(checked: boolean) { void persistHostSettings({ allowRemoteAssistance: checked }); }
function onVerificationModeChange(value: AcceptableValue) {
  if (typeof value === "string") void persistHostSettings({ verificationMode: value as VerificationMode });
}
function onRefreshAfterEndChange(enabled: boolean) { void persistHostSettings({ refreshTemporaryCodeAfterControlledEnd: enabled }); }
function refreshTemporaryCode() { void store.refreshTemporaryVerificationCode(); }
async function copyLocalDeviceInfo() {
  const settings = hostSettings.value;
  if (!hostIdentity.value || !settings || !store.snapshot?.ready) return;
  const code = settings.verificationMode === "CUSTOM_CODE" ? settings.customVerificationCode : settings.temporaryVerificationCode;
  try { await navigator.clipboard.writeText('设备 ID: ' + hostIdentity.value.deviceId + '\n验证码: ' + code); }
  catch { store.errorMessage = "无法复制，请手动选中设备 ID 和验证码"; }
}

const remoteAddress = ref("");
const remotePort = ref("46661");
const remoteDeviceId = ref("");
const remoteAccessCode = ref("");
const remoteCodec = ref<"HEVC" | "H264">("HEVC");
const discovering = ref(false);
const discoveredDevices = ref<DiscoveredDeviceView[]>([]);
const activeCtrl = computed(() => store.controllerSession);
const ctrlActive = computed(() => {
  const state = activeCtrl.value?.stateLabel;
  return Boolean(state && ["CONNECTING", "PAIRING", "NEGOTIATING", "PREPARING", "STREAMING"].includes(state));
});

async function scanLanDevices() {
  if (!store.snapshot?.ready || discovering.value) return;
  discovering.value = true;
  try { discoveredDevices.value = await store.discoverDevices(1200); }
  finally { discovering.value = false; }
}
function selectDiscoveredDevice(device: DiscoveredDeviceView) {
  remoteAddress.value = device.lanAddress;
  remotePort.value = String(device.controlPort || 46661);
  remoteDeviceId.value = device.deviceId;
}
function onCodecPrefChange(value: AcceptableValue) {
  if (typeof value === "string") remoteCodec.value = value as "HEVC" | "H264";
}
function connectRemoteDesktop() {
  const addr = remoteAddress.value.trim();
  if (!addr) { store.errorMessage = "请输入目标电脑 IP 或先扫描局域网设备"; return; }
  const port = Number.parseInt(remotePort.value, 10) || 46661;
  void store.startControllerSession({
    hostAddress: addr,
    controlPort: port,
    hostDeviceId: remoteDeviceId.value.trim() || undefined,
    accessCode: remoteAccessCode.value.trim(),
    requestedCodec: remoteCodec.value,
  });
}
function disconnectRemoteDesktop() {
  if (activeCtrl.value?.sessionId) void store.stopControllerSession(activeCtrl.value.sessionId);
}
</script>

<template>
  <section class="grid min-h-full content-start">
    <header class="border-b border-slate-300 px-6 py-5">
      <h2 class="text-2xl font-semibold tracking-tight">远程</h2>
    </header>

    <div class="px-6 py-5">
      <p v-if="!store.snapshot?.ready" class="mb-4 text-sm text-slate-500">请启动 AkaDesk 桌面应用查看本机连接信息。</p>
      <Tabs default-value="remote-assist" class="grid gap-4">
        <TabsList class="h-auto gap-0 border-slate-300">
          <TabsTrigger value="remote-assist" class="h-11 px-5 data-[state=active]:border-sky-500 data-[state=active]:text-slate-900">远程协助</TabsTrigger>
          <TabsTrigger value="control-remote" class="h-11 px-5 data-[state=active]:border-sky-500 data-[state=active]:text-slate-900">控制其他电脑</TabsTrigger>
        </TabsList>

        <TabsContent value="remote-assist" class="mt-0">
          <div class="border border-slate-300 bg-white">
            <section class="flex items-center justify-between border-b border-slate-300 px-5 py-4">
              <div>
                <div class="text-sm font-medium">允许他人协助</div>
                <p class="mt-1 text-xs text-slate-500">关闭后会立即结束当前屏幕共享。</p>
              </div>
              <Switch
                :disabled="!store.snapshot?.ready"
                :model-value="hostSettings?.allowRemoteAssistance"
                class="data-[state=unchecked]:border-slate-400 data-[state=unchecked]:bg-slate-300 data-[state=checked]:border-sky-500 data-[state=checked]:bg-sky-500"
                @update:model-value="onAllowRemoteAssistanceChange"
              />
            </section>

            <section class="border-b border-slate-300 px-5 py-4">
              <div class="grid gap-3 md:grid-cols-[minmax(220px,1fr)_140px_170px_88px_96px] md:items-end md:justify-between">
                <div class="min-w-0">
                  <div class="text-xs text-slate-500">本设备 ID</div>
                  <div class="mt-2 break-all font-mono text-base font-semibold tracking-wide">{{ formattedLocalDeviceId || "--" }}</div>
                </div>

                <div>
                  <div class="text-xs text-slate-500">验证码</div>
                  <div class="mt-2 flex h-9 max-w-[140px] items-center border border-slate-300 px-3 text-sm font-medium tracking-[0.12em]">
                    {{ verificationLabel }}
                  </div>
                </div>

                <div>
                  <div class="text-xs text-slate-500">验证方式</div>
                  <Select :disabled="!store.snapshot?.ready" :model-value="selectedVerificationMode" @update:model-value="onVerificationModeChange">
                    <SelectTrigger class="mt-2 h-9 w-full rounded-none border-slate-300 bg-white">
                      <SelectValue>{{ verificationModeLabel }}</SelectValue>
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem v-for="option in verificationOptions" :key="option.value" :value="option.value">
                        {{ option.label }}
                      </SelectItem>
                    </SelectContent>
                  </Select>
                </div>

                <div v-if="selectedVerificationMode === 'TEMPORARY_CODE'">
                  <div class="text-xs text-slate-500">设置</div>
                  <DropdownMenu>
                    <DropdownMenuTrigger as-child>
                      <Button variant="outline" class="mt-2 h-9 w-full rounded-none border-slate-300 bg-white px-0 hover:bg-slate-50">
                        <EllipsisVertical class="size-4 text-slate-500" />
                      </Button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="start" class="w-44 rounded-none border-slate-300 p-0">
                      <DropdownMenuItem class="rounded-none border-b border-slate-300 px-3 py-2 focus:bg-slate-100" @select="refreshTemporaryCode">
                        <RefreshCcw class="size-4" />
                        立即刷新
                      </DropdownMenuItem>
                      <DropdownMenuItem class="rounded-none border-b border-slate-300 px-3 py-2 focus:bg-slate-100" @select="onRefreshAfterEndChange(true)">
                        自动刷新：被控结束后
                      </DropdownMenuItem>
                      <DropdownMenuItem class="rounded-none px-3 py-2 focus:bg-slate-100" @select="onRefreshAfterEndChange(false)">
                        自动刷新：关闭
                      </DropdownMenuItem>
                    </DropdownMenuContent>
                  </DropdownMenu>
                </div>
                <div v-else></div>

                <div>
                  <div class="text-xs text-slate-500">复制</div>
                  <Button variant="outline" class="mt-2 h-9 w-full rounded-none border-slate-300 px-3" :disabled="!store.snapshot?.ready" @click="copyLocalDeviceInfo">
                    <Copy class="size-4" />
                  </Button>
                </div>
              </div>

              <p class="mt-3 text-xs text-slate-500">
                使用“两种”时，临时验证码和自定义验证码任意一种均可连接。
              </p>
            </section>

            <section class="px-5 py-4 text-sm text-slate-500">
              支持 Android 与 Windows 原生主控查看电脑画面、接收电脑声音、操作鼠标键盘和调整显示设置。
            </section>
          </div>
        </TabsContent>

        <TabsContent value="control-remote" class="mt-0">
          <div class="grid gap-4">
            <div class="border border-slate-300 bg-white">
              <section class="flex items-center justify-between border-b border-slate-300 px-5 py-4">
                <div>
                  <div class="text-sm font-medium">发起原生远控会话</div>
                  <p class="mt-1 text-xs text-slate-500">由原生核心拉起独立 D3D11 硬件解码窗口，UI 不参与编解码与输入捕获。</p>
                </div>
                <Button variant="outline" class="h-9 rounded-none border-slate-300 px-3" :disabled="!store.snapshot?.ready || discovering" @click="scanLanDevices">
                  <Radar class="mr-2 size-4" />
                  {{ discovering ? "扫描中…" : "扫描局域网" }}
                </Button>
              </section>

              <section v-if="discoveredDevices.length > 0" class="border-b border-slate-300 px-5 py-3">
                <div class="mb-2 text-xs text-slate-500">已发现设备</div>
                <div class="grid gap-2 md:grid-cols-2">
                  <button
                    v-for="device in discoveredDevices"
                    :key="device.deviceId"
                    type="button"
                    class="flex items-center justify-between border border-slate-300 px-3 py-2 text-left text-sm hover:bg-slate-50"
                    @click="selectDiscoveredDevice(device)"
                  >
                    <div class="min-w-0">
                      <div class="truncate font-medium">{{ device.displayName || device.hostname }}</div>
                      <div class="truncate font-mono text-xs text-slate-500">{{ device.lanAddress }}:{{ device.controlPort }} · {{ device.platform }}</div>
                    </div>
                    <span class="shrink-0 text-xs text-sky-600">填入</span>
                  </button>
                </div>
              </section>

              <section class="grid gap-3 px-5 py-4 md:grid-cols-[minmax(180px,1.2fr)_100px_140px_160px_140px]">
                <div>
                  <div class="text-xs text-slate-500">目标 IP / 主机名</div>
                  <Input v-model="remoteAddress" placeholder="例如 192.168.123.100" class="mt-2 h-9 rounded-none border-slate-300" />
                </div>
                <div>
                  <div class="text-xs text-slate-500">端口</div>
                  <Input v-model="remotePort" placeholder="46661" class="mt-2 h-9 rounded-none border-slate-300 font-mono" />
                </div>
                <div>
                  <div class="text-xs text-slate-500">验证码</div>
                  <Input v-model="remoteAccessCode" placeholder="临时/自定义码" class="mt-2 h-9 rounded-none border-slate-300 font-mono" />
                </div>
                <div>
                  <div class="text-xs text-slate-500">视频编码</div>
                  <Select :model-value="remoteCodec" @update:model-value="onCodecPrefChange">
                    <SelectTrigger class="mt-2 h-9 w-full rounded-none border-slate-300 bg-white">
                      <SelectValue>{{ remoteCodec === 'H264' ? '强制 H.264 硬解' : 'HEVC 优先' }}</SelectValue>
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="HEVC">HEVC 优先</SelectItem>
                      <SelectItem value="H264">强制 H.264 硬解</SelectItem>
                    </SelectContent>
                  </Select>
                </div>
                <div class="flex items-end">
                  <Button
                    v-if="!ctrlActive"
                    class="h-9 w-full rounded-none bg-sky-600 text-white hover:bg-sky-700"
                    :disabled="!store.snapshot?.ready"
                    @click="connectRemoteDesktop"
                  >
                    <MonitorUp class="mr-2 size-4" />
                    连接
                  </Button>
                  <Button
                    v-else
                    variant="outline"
                    class="h-9 w-full rounded-none border-red-300 text-red-700 hover:bg-red-50"
                    @click="disconnectRemoteDesktop"
                  >
                    断开
                  </Button>
                </div>
              </section>
            </div>

            <div v-if="activeCtrl" class="border border-slate-300 bg-white px-5 py-4">
              <div class="flex items-center justify-between">
                <div>
                  <div class="text-sm font-medium">{{ activeCtrl.peerName || activeCtrl.hostAddress }} · {{ activeCtrl.stateLabel }}</div>
                  <p class="mt-1 font-mono text-xs text-slate-500">
                    {{ activeCtrl.codecLabel || '--' }} ({{ activeCtrl.decoderName || '--' }}) · {{ activeCtrl.width }}x{{ activeCtrl.height }} · {{ activeCtrl.fps }} fps · 已解码 {{ activeCtrl.framesDecoded }} 帧 · 丢包 {{ activeCtrl.packetsLost }}/{{ activeCtrl.packetsReceived }} · {{ activeCtrl.bitrateKbps }} kbps
                  </p>
                  <p v-if="activeCtrl.latestError" class="mt-1 text-xs text-red-600">{{ activeCtrl.latestError }}</p>
                </div>
                <div class="text-xs text-slate-500">
                  {{ activeCtrl.relativeMouse ? '相对鼠标已锁定' : '绝对鼠标' }} · {{ activeCtrl.muted ? '已静音' : '声音开启' }}
                </div>
              </div>
              <p class="mt-2 text-xs text-slate-500">
                原生窗口快捷键：Ctrl+Alt+Shift+Q 断开 · M 静音 · R 相对鼠标 · F 全屏 · K 请求关键帧
              </p>
            </div>
          </div>
        </TabsContent>

      </Tabs>
    </div>


  </section>
</template>
