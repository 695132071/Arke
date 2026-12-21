---
default: patch
---

Moving folders whose files end up on paths longer than 260 characters works to any drive, as copying them does, instead of failing with "path too long"; a file is only removed from the old place once its copy is complete, and undo brings all of it back (#2234)

<!-- zh-TW -->
移動資料夾時，即使裡面的檔案到了目的地路徑會超過 260 個字元，也能移到任何磁碟，不再出現「路徑太長」；每個檔案都確認複製完整後，才會從原處移除，復原也會全部搬回來 (#2234)

<!-- zh-CN -->
移动文件夹时，即使里面的文件到了目标位置路径会超过 260 个字符，也能移动到任何磁盘，不再出现“路径太长”；每个文件都确认复制完整后，才会从原处移除，撤销也会全部移回来 (#2234)
