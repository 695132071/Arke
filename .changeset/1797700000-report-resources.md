---
default: patch
---

Problem reports now say how many handles, GDI and USER objects and threads Arke holds, and the log notes when one of them doubles, so a slow leak can be found

<!-- zh-TW -->
問題回報現在會附上 Arke 持有的控制代碼、GDI 與 USER 物件和執行緒數量，任一項變成兩倍時記錄檔也會記一行，方便找出緩慢的資源洩漏

<!-- zh-CN -->
问题反馈现在会附上 Arke 持有的句柄、GDI 和 USER 对象以及线程数量，任一项翻倍时日志也会记一行，方便找出缓慢的资源泄漏
