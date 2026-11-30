//! Simplified Chinese texts of the server: one entry per text of texts.rs (the English source and what each one is),
//! with the same parameters, written like zh_tw.rs. Words as in web/src/lib/i18n/glossary.md.

use super::texts::Text::{self, *};

pub(super) const TEXTS: &[(Text, &str)] = &[
    // Every notification email
    (MailOpen, "\n打开：{link}\n"),
    (MailFooter, "\n—\n你收到这封邮件，是因为你在 {site} 开启了邮件通知。如果不想再收到，请在 {site} 点击铃铛并打开“通知设置”。\n"),
    (MyFiles, "我的文件"),
    (AllFiles, "全部文件"),
    (RoleOwner, "所有者"),
    (RoleManager, "管理者"),
    (RoleEditor, "编辑者"),
    (RoleViewer, "查看者"),
    // Shared with you
    (SharedSpaceSubject, "{by} 将你添加到了空间“{name}”"),
    (SharedItemSubject, "{by} 与你共享了“{name}”"),
    (SharedBody, "{subject}。\n\n你的角色：{role}。\n"),
    (SharedEnds, "你的访问权限将于 {ends} 结束。\n"),
    // Access ending
    (ExpiringSubject, "你对“{name}”的访问权限即将结束"),
    (ExpiringBody, "你对“{name}”的访问权限（{role}）将于 {ends} 结束，之后将无法再打开。如果仍然需要，请让共享给你的人延长期限。\n"),
    // Space almost full
    (SpaceFullSubject, "空间“{name}”快满了"),
    (SpaceFullBody, "“{name}”已使用 {used}（共 {quota}，{percent}%）。空间满了以后将无法再添加文件。请删除不再需要的文件并清空回收站，或请管理员增加空间容量。\n"),
    // Backups
    (BackupFailingSubject, "备份“{backup}”失败"),
    (BackupFailingBody, "“{backup}”最新的快照因错误而中止：{error}\n"),
    (BackupWaitingSubject, "备份“{backup}”无法连接到存储位置"),
    (BackupWaitingBody, "无法连接到“{backup}”的存储位置：{error}\n系统每隔几分钟会自动重试。\n"),
    (BackupOverdueSubject, "备份“{backup}”已逾期"),
    (BackupOverdueBody, "“{backup}”超过预定时间仍未完成快照。\n"),
    (BackupOkSubject, "备份“{backup}”已恢复正常"),
    (BackupOkBody, "“{backup}”又完成了一次完整快照。\n"),
    (BackupNewest, "\n最新的完整快照：{since}。\n"),
    (DatabaseBackup, "数据库"),
    (BackupSee, "\n请在“控制面板 › 备份”中查看。\n"),
    // Administrator alerts
    (AlertFiringSubject, "警报：{what}"),
    (AlertFiringBody, "{what}。\n{reason}\n要发送哪些警报，请到“控制面板 › 管理员警报”设置。\n"),
    (AlertResolvedSubject, "已解除：{what}"),
    (AlertResolvedBody, "已经结束：{what}。\n"),
    (AlertReason, "原因：{error}\n"),
    (AlertTestSubject, "{site} 的测试警报"),
    (AlertTestBody, "若您能看到这封邮件，说明 {site} 的管理员警报可以通过电子邮件送达。\n"),
    (AlertWhatUsageDisk, "存储位置“{location}”已使用 {percent}%"),
    (AlertWhatDataDisk, "数据文件夹所在的磁盘已使用 {percent}%"),
    (AlertWhatErrors, "存储位置“{location}”有 {percent}% 的操作失败"),
    (AlertWhatOffline, "无法连接到存储位置“{location}”"),
    (AlertWhatSignInsIp, "最近 {minutes} 分钟内，来自 {ip} 的登录失败 {count} 次"),
    (AlertWhatSignInsUser, "最近 {minutes} 分钟内，账号“{username}”登录失败 {count} 次"),
    (AlertWhatCertificate, "FTP 证书将在 {days} 天后到期"),
    (AlertWhatDirectory, "无法连接用于登录的目录"),
    (AlertWhatBackup, "备份“{name}”需要处理"),
    (AlertWhatReplica, "镜像“{name}”需要处理"),
    // Replicas
    (ReplicaDegradedSubject, "镜像“{policy}”未全部保持"),
    (ReplicaDegradedBody, "“{policy}”应保持 {wanted} 个镜像，目前只有 {current} 个：有目标位置无法连接、出现故障、存有损坏的镜像或进度落后。\n"),
    (ReplicaOkSubject, "镜像“{policy}”已恢复正常"),
    (ReplicaOkBody, "“{policy}”又保持了全部镜像。\n"),
    (ReplicaSee, "\n请在“控制面板 › 镜像”中查看。\n"),
    // Files received through a link
    (LinkUploadSubject, "有人通过链接将“{file}”上传到了“{name}”"),
    (LinkUploadBody, "有人通过你创建的可接收文件的链接，将“{file}”上传到了“{name}”。\n"),
    // New app password
    (AccessReviewSubject, "访问权限该审查了"),
    (AccessReviewBody, "请在控制面板 › 访问权限审查中检查谁能访问哪些内容，然后标记为已审查。当前设置每 {days} 天审查一次。\n"),
    (AppPasswordSubject, "你的账号创建了应用密码“{name}”"),
    (AppPasswordBody, "你的账号刚刚创建了应用密码“{name}”（{access}），来源地址 {ip}。\n\n如果不是你创建的，请在账号菜单的“应用密码”中移除它，并修改你的密码。\n"),
    (AppPasswordReadOnly, "只能读取文件"),
    (AppPasswordReadWrite, "读取并更改文件"),
    (ApiTokenSubject, "你的账号创建了 API 令牌“{name}”"),
    (ApprovalTrashDelete, "永久删除回收站中的项目"),
    (ApprovalTrashEmpty, "清空回收站"),
    (ApprovalShareCreate, "创建分享链接"),
    (ApprovalShareUpdate, "更改分享链接"),
    (ApprovalAccessCreate, "让某人或群组访问项目"),
    (ApprovalAccessDelete, "移除访问权限"),
    (ApprovalRestriction, "限制文件夹，或解除限制"),
    (ApprovalBucketUpdate, "开启或关闭 S3 bucket"),
    (ApprovalBucketDelete, "移除 S3 bucket"),
    (ApprovalKeyRevoke, "开启或关闭 S3 bucket 的访问密钥"),
    (ApprovalKeyDelete, "移除 S3 bucket 的访问密钥"),
    (ApprovalFtpUpdate, "更改 FTP 接收文件夹"),
    (ApprovalFtpDelete, "移除 FTP 接收文件夹"),
    (ApprovalSubject, "API 令牌“{name}”请求你批准"),
    (
        ApprovalBody,
        "API 令牌“{name}”请求：{summary}。\n\n请在十分钟内打开 {link} 查看它会更改什么，然后批准或拒绝。如果你不知道这个请求，请拒绝它，并到账号菜单的“API 令牌”移除这个令牌。\n",
    ),
    (ApiTokenBody, "你的账号刚刚创建了 API 令牌“{name}”，来源地址 {ip}。\n\n如果不是你创建的，请在账号菜单的“API 令牌”中移除它，并修改你的密码。\n"),
    // New sign-in method
    (SignInMethodSubject, "你的账号关联了 {provider} 账号"),
    (
        SignInMethodBody,
        "你的账号刚刚关联了 {provider} 账号{account}，来源地址 {ip}。今后可以用它登录你的账号，无需密码。\n\n如果不是你关联的，请在账号菜单的“登录方式”中取消关联，并修改你的密码。\n",
    ),
    (SignInMethodAccount, "（{account}）"),
    // Test email
    (TestSubject, "{site} 的测试邮件"),
    (TestBody, "这是 {site} 发送的测试邮件。能收到这封邮件，说明邮件通知可以正常发送。\n"),
    // Forgot password
    (ResetSubject, "重置 {site} 的密码"),
    (
        ResetBody,
        "有人请求重置 {site} 上账号“{username}”的密码。\n\n请在一小时内打开以下链接设置新密码（仅可使用一次）：\n{link}\n\n如果不是你本人操作，请忽略这封邮件，你的密码不会改变。\n",
    ),
    // The email address changed
    (EmailChangedSubject, "你在 {site} 的邮箱地址已更改"),
    (
        EmailChangedBody,
        "{site} 上账号“{username}”的邮箱地址已改为 {new}，今后的通知和重置密码链接都会发送到该地址。\n\n如果不是你本人更改的，请立即修改密码或联系管理员。\n",
    ),
    (EmailChangedNone, "（无）"),
    // Names given to what ThirtyFile creates
    (FilesOf, "{username} 的文件"),
    (ConflictCopy, "{name}（冲突副本）"),
    (RestoredFolder, "还原 {space} {date}"),
];
