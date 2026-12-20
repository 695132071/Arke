---
default: patch
---

The whole-computer search index no longer saves itself again every few seconds on a busy system drive (about 100 GB written in 40 minutes): changes inside folders it leaves out are ignored, and the rest are folded in at quiet moments (#2009)

<!-- zh-TW -->
整台電腦的搜尋索引不再在忙碌的系統碟上每幾秒就整份重存（40 分鐘約寫入 100 GB）：索引略過的資料夾裡的變更不再收進來，其餘變更在空閒時才併入 (#2009)

<!-- zh-CN -->
整台电脑的搜索索引不再在繁忙的系统盘上每几秒就整份重存（40 分钟约写入 100 GB）：索引略过的文件夹里的变更不再收进来，其余变更在空闲时才并入 (#2009)
