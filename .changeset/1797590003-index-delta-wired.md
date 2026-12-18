---
default: patch
---

The whole-computer index keeps what changed since it was saved in far less memory and searches it as fast as the rest, and folders whose contents changed are still sized from the index instead of being walked again (#2009)

<!-- zh-TW -->
整台電腦的索引記錄儲存後的變更時佔用的記憶體少得多，搜尋這些變更也和其他項目一樣快；內容有變動的資料夾仍直接從索引計算大小，不必重新掃描 (#2009)

<!-- zh-CN -->
整台电脑的索引记录保存后的变更时占用的内存少得多，搜索这些变更也和其他项目一样快；内容有变动的文件夹仍直接从索引计算大小，不必重新扫描 (#2009)
