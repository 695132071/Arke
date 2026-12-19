---
default: patch
---

The whole-computer index keeps a file per drive: adding a drive indexes only that drive, a drive that is unplugged for a while finds its index again when it comes back, and changes on one drive no longer rewrite the others' index. An index saved by an earlier version is used as it is and split the next time it folds its changes in

<!-- zh-TW -->
整台電腦的索引改為每顆磁碟一個檔案：新增磁碟時只索引那一顆，暫時拔掉的磁碟接回來時仍能用原本的索引，某顆磁碟的變更也不再重寫其他磁碟的索引。舊版存的索引會照常使用，下次併入變更時再拆開

<!-- zh-CN -->
整台电脑的索引改为每个磁盘一个文件：新增磁盘时只索引那一个，暂时拔掉的磁盘接回来时仍能用原来的索引，某个磁盘的变更也不再重写其他磁盘的索引。旧版保存的索引会照常使用，下次并入变更时再拆开
