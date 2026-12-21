---
default: patch
---

Right-clicking puts less load on the rest of the system: the hidden windows that menu extensions need are kept for the next menu instead of being made again every time. With a program that leaks drawing resources running, such as RustDesk 1.5.5, making them could freeze every window for a moment (#2436)

<!-- zh-TW -->
按右鍵時對整台電腦的負擔變小：選單擴充需要的隱藏視窗會留給下一次選單用，不再每次重建。在有程式漏放繪圖資源時（例如 RustDesk 1.5.5），重建這些視窗可能讓所有視窗停頓一下 (#2436)

<!-- zh-CN -->
点右键时对整台电脑的负担变小：菜单扩展需要的隐藏窗口会留给下一次菜单用，不再每次重建。在有程序泄漏绘图资源时（例如 RustDesk 1.5.5），重建这些窗口可能让所有窗口停顿一下 (#2436)
