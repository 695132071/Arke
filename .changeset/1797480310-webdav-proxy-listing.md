---
default: patch
---

A WebDAV server behind a reverse proxy no longer lists its own folder as an item inside itself, a server that refuses a request no longer says "an item with the same name exists", and the log no longer shows the user name in a location's address (#1991)

<!-- zh-TW -->
放在反向代理後面的 WebDAV 伺服器，不再把資料夾自己列成裡面的一個項目；伺服器拒絕請求時不再誤報「已有相同名稱的項目」；記錄檔也不再顯示位置位址裡的使用者名稱 (#1991)

<!-- zh-CN -->
放在反向代理后面的 WebDAV 服务器，不再把文件夹自己列成里面的一个项目；服务器拒绝请求时不再误报“已有相同名称的项目”；日志也不再显示位置地址里的用户名 (#1991)
