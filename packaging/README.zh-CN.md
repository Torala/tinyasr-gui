# TinyASR Studio 简体中文版 0.4.0

适用于 Windows 10 / 11 x64。安装包内含完整模型和微软签名的 WebView2 离线运行时。若系统已有 WebView2，安装程序将跳过运行时安装。请预留至少 4 GB 空间。

- 双击离线安装包，按提示安装。之后从开始菜单打开「TinyASR Studio 中文版」。
- 也可以保留 tinyasr-gui.exe 与 models 目录在同一位置，双击 EXE。若无法启动，请先安装同目录下的 WebView2 运行时。
- 工作台可测试麦克风。到「模型与语言」切换模型和识别语言。随附的模型齐全时，首次打开默认选择中文模型。
- 中文版独立保存设置，默认不联网检查更新。手动检查更新和下载模型仍需联网。
- 模型来源为 https://github.com/dkaraush/tinyasr/tree/39021c5372df3d311c9968583c60331e03ab097b/models 。38 个语音识别模型与 Silero VAD 供 GUI 使用。TinyLID 和 TinyPar 一并附上，当前 GUI 不调用它们。
- 孟加拉语使用 bn 或 gu-bn-pa-si-or-as；旁遮普语使用 gu-bn-pa-si-or-as；泰米尔语使用 ta-te-kn-ml；印地语使用 hi-mr-ur。模型文件名以 .tzf.gz 结尾，保留压缩格式即可。
- 源码见 https://github.com/Torala/tinyasr-gui/tree/feature/audio-inputs 。GUI 与引擎的对应源码也随包提供。应用和安装包未做代码签名。

## 工作台输入

- 单文件识别和批量识别可选择 WAV、MP3、FLAC、AAC、M4A（AAC）或 Ogg Vorbis。结果按文件名分组，可复制、清空或取消剩余任务。不会自动写入其他程序。
- 在「模型与语言」选定对应语种后再开始。多语言模型设为自动时沿用模型首个语言，混合语种请分批选择。
- 「识别系统音频」使用 Windows 默认播放设备的 WASAPI 回环，包含该设备上所有应用的声音。点击「停止系统音频」结束并显示尾句。无需麦克风。
- 开始听写仅在启动成功后按偏好隐藏窗口。指定的麦克风失效时，请在「音频输入」重新选择设备。
