# 窗渡 PaneFerry 官网维护

[官网](https://chenrgsix.github.io/pane-ferry/)使用 GitHub Pages，直接托管 [website](../website/) 内的静态文件。安装包来自项目的 GitHub Releases。网站无需构建，关闭 JavaScript 后仍能阅读说明、浏览所有场景和下载文件。

## 页面与导航

```text
/pane-ferry/
├── guide/
├── faq/
└── download/
```

| 页面 | 主要任务 | 上级 | 主要入口 |
| --- | --- | --- | --- |
| [产品概览](https://chenrgsix.github.io/pane-ferry/) | 了解局域网单窗口共享，按应用所在系统选择场景 | 无 | 品牌标志、主导航 |
| [快速开始](https://chenrgsix.github.io/pane-ferry/guide/) | 从安装、配对到连接 Firefox 和重连 | 首页 | 首屏、系统场景、下载页 |
| [常见问题](https://chenrgsix.github.io/pane-ferry/faq/) | 按故障现象排查问题，查阅平台限制和许可 | 首页 | 首页问答、快速开始 |
| [下载](https://chenrgsix.github.io/pane-ferry/download/) | 选安装包，核对签名状态和 SHA-256 | 首页 | 首屏按钮、平台图标、教程 |

```mermaid
graph TD
  subgraph 主导航
    HOME[产品概览] --> GUIDE[快速开始]
    HOME --> FAQ[常见问题]
    HOME --> DOWNLOAD[下载]
  end
  DOWNLOAD --> GUIDE
  GUIDE --> FAQ
  FAQ --> DOWNLOAD
  DOWNLOAD --> RELEASES[GitHub Releases]
  subgraph 页脚资源
    ISSUES[反馈问题]
    LICENSE[许可证]
    MAP[站点地图]
    LLM[项目概要]
  end
```

四页共用同一导航顺序，最右侧链接到项目仓库。子页用面包屑返回首页，教程和问答使用页内目录。添加页面时同步维护各页导航、正文链接、[站点地图](../website/sitemap.xml) 和[项目概要](../website/llms.txt)。站内目录 URL 保留结尾的斜线。404 页面使用带项目路径的链接，以便从任意层级返回首页。

## 更新正式版本

1. 对照[发布页](https://github.com/chenrgSix/pane-ferry/releases)和相应标签下的使用教程，核对平台、架构、签名状态、共享条件和试验性功能。开发分支的功能等正式发布后再写入官网。
2. 更新下载链接、文件名、大小、发布日期、校验值及版本说明。更新首页标记和 `SoftwareApplication`、文档链接、问答及 `llms.txt`。安装包直接链接到对应版本，避免浮动链接与旧校验值混用。
3. 更换域名或路径时，检查 canonical、Open Graph、JSON-LD、404 导航、项目概要、站点地图、离线测试中的基址及仓库 Website 字段。

## 验证与发布

在仓库根目录用 Node.js 22 和 Python 3 运行以下命令。在本机打开 [预览](http://127.0.0.1:48763/pane-ferry/)，确认手机菜单、场景切换、窗口拖动、文件校验值和页内跳转。

```sh
node --check website/assets/site.js
node tests/unit/website.mjs
preview_dir=$(mktemp -d)
ln -s "$PWD/website" "$preview_dir/pane-ferry"
python3 -m http.server 48763 --bind 127.0.0.1 --directory "$preview_dir"
```

提交站点改动后，使用下列命令提取独立发布分支。比较两个目录树的哈希并查看实际发布文件。GitHub Pages 的来源是 `codex/website` 分支根目录，保留 `.nojekyll`。

```sh
git subtree split --quiet --prefix=website --branch=codex/website
git rev-parse HEAD:website 'codex/website^{tree}'
git ls-tree -r --name-only codex/website
```

发布时只推送该分支。若远端分支已发生其他变更，先核对差异并将网站改动同步回 `website/`。可通过在源目录提交修复并重新发布来回滚改动。

```sh
git push origin refs/heads/codex/website:refs/heads/codex/website
gh api repos/chenrgSix/pane-ferry/pages/builds/latest --jq '{status,commit,error}'
```

部署成功后检查 [sitemap.xml](https://chenrgsix.github.io/pane-ferry/sitemap.xml) 中的所有页面、随机不存在的 URL 和本次修改的资源。浏览器检查应包括页面标题、面包屑、JSON-LD、禁用脚本和返回操作。

## 上线检查记录

2026-12-15 首次发布，内容对应 v0.1.5。[Pages 部署记录](https://github.com/chenrgSix/pane-ferry/actions/runs/49454001617)的提交为 `df3c83f`。

- 站点地图中的 4 个 HTTPS 地址均直接返回 200。HTTP 首页重定向至 HTTPS。不存在的路径返回 404。四个安装包逐一下载校验，与正式版 `SHA256SUMS` 相符。
- macOS 上用临时 Chromium 检查桌面和手机页面，覆盖 320 至 1920 像素宽度。四页在 390 和 1440 像素下的 axe 自动检查均为 0 项违规。
- [Schema.org 验证器](https://validator.schema.org/)渲染四页，均为 0 错误、0 警告。首页声明站点和软件，子页声明网页与面包屑。当前没有可标注的公开评分或评价，不满足 [Google 软件富结果要求](https://developers.google.com/search/docs/appearance/structured-data/software-app)。不虚构评分或标注虚假用户评论。
- 移动端 Lighthouse 13.8 单次实验室结果为性能 97、无障碍 100、最佳实践 100、SEO 100，LCP 1.8 秒、CLS 0。真实用户性能、Search Console 收录和 AI 引用率尚未测量。
- 13 种搜索或 AI 请求标识模拟访问首页都返回 200。项目路径提供 `robots.txt`，但[有效规则取决于域名根目录](https://developers.google.com/search/docs/crawling-indexing/robots/create-robots-txt)。上线时 [根目录 robots.txt](https://chenrgsix.github.io/robots.txt) 返回 404，未阻止抓取。域名根目录由账号级站点管理。

## 视觉资源

新蓝色标志为[手绘 SVG](../website/assets/paneferry.svg)，供网站和浏览器使用。首页使用内置 imagegen 生成渡船插画，按 [1120 像素](../website/assets/lake-1120.webp) 和 [1923 像素](../website/assets/lake-1923.webp) 两种宽度提供 WebP。[分享图](../website/assets/preview.jpg)由官网页面排版渲染，尺寸为 1200 × 630。

<details>
<summary>插画生成原始提示词</summary>

```text
An original extremely beautiful ultra-wide panoramic editorial illustration, aspect ratio 2.35:1 landscape.
Full bleed artwork ONLY, for an elegant technology website hero background.
A lone white and vibrant cobalt blue small passenger ferry with a few warm tangerine details and a row of dark blue cabin windows, sailing to the right across a sparkling blue alpine lake, leaving a graceful sweeping long curving white wake trailing left.
View from a slightly elevated perspective, side and front of ferry visible.
IMPORTANT asymmetric composition: center of the ferry at 73% from the LEFT, 62% from the TOP, ferry itself about 13% of image width.
Majestic, beautifully layered cerulean blue mountains and headlands with fine indigo pine tree detail cascading down from the far right edge, receding into the center in light misty blue tones.
A few small white fluffy sunlit clouds and tiny soaring gulls in the right sky.
Horizon at about 49% image height.
Bright pale powder blue creamy sky, vast luminous almost off-white upper LEFT two-fifths left open with very soft atmosphere for negative space, even the water in the left half is almost white from the sun's glare, gradually changing into rich azure blue lake surface toward bottom right.
A few subtle, defined elegant fine horizontal blue ripples, glistening light points and aqueous blue reflections.
A stunning blend of modern Japanese landscape illustration, fine gouache, vintage Swiss lake travel posters and a subtly grainy screen print on smooth paper.
Exquisitely detailed yet clean, crisp contours, expansive still peaceful summer morning feeling.
Sophisticated limited color palette of white, airy cool pale sky blues and vivid cobalt ultramarine, a tiny bit of orange only on boat.
No land on left, no foreground objects obscuring water, no text, no letters or numbers, no UI, no logo, no borders, no captions, no collage.
```

</details>
