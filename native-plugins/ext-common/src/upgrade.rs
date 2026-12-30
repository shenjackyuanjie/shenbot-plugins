//! 只解析升级命令、核验宿主权限并请求热切。构建策略归 shenctl。
use ica_ext_sdk::{HostClient, NewMessage, SdkError, SendMessage};
pub use shenctl::set_shared_directory;
use std::future::Future;

/// 包名只能来自编译期，不能从聊天消息选取任意包或工作目录。
#[macro_export]
macro_rules! upgrade {
    ($command:expr) => {
        $crate::Upgrade::new($command, env!("CARGO_PKG_NAME"))
    };
}

pub struct Upgrade {
    pub command: &'static str,
    package: &'static str,
}

impl Upgrade {
    pub const fn new(command: &'static str, package: &'static str) -> Self {
        Self { command, package }
    }
    /// 在业务解析前、插件原有房间过滤后调用。返回 true 表示命令已消费。
    pub async fn handle(&self, host: &HostClient, msg: &NewMessage) -> bool {
        self.handle_with(host, msg, |reply| host.send_message(reply))
            .await
    }

    /// 需要登记出站回显的插件可自定义回执发送方式。
    pub async fn handle_with<F, Fut>(&self, host: &HostClient, msg: &NewMessage, send: F) -> bool
    where
        F: Fn(SendMessage) -> Fut,
        Fut: Future<Output = Result<(), SdkError>>,
    {
        if msg.is_from_self || msg.room_id == 0 || msg.is_reply {
            return false;
        }
        let mut words = msg.content.split_whitespace();
        if words.next() != Some(self.command) || words.next() != Some("upgrade") {
            return false;
        }
        let reply = |text: String| {
            send(SendMessage {
                room_id: msg.room_id,
                reply_to: Some(msg.msg_id.clone()),
                text: Some(text),
                images: Vec::new(),
            })
        };
        if !msg.is_admin {
            let _ = reply("仅宿主管理员可以升级插件。".into()).await;
            return true;
        }
        let pull = match (words.next(), words.next()) {
            (None, _) => false,
            (Some("git"), None) => true,
            _ => {
                let _ = reply(format!("用法：{} upgrade [git]", self.command)).await;
                return true;
            }
        };

        if !host.scoped_reload_allowed() {
            let _ = reply("共享插件未获自重载权限，未构建。".into()).await;
            return true;
        }
        let work = match shenctl::Build::prepare(self.package) {
            Ok(work) => work,
            Err(reason) => {
                let _ = reply(reason.into()).await;
                return true;
            }
        };
        let action = if pull {
            "快进更新并构建"
        } else {
            "从本地源码构建"
        };
        let _ = reply(format!("正在{action} {}，成功后请求热重载。", self.package)).await;
        let result = match work.run_build(pull).await {
            Err(reason) => reason,
            Ok(()) => match host
                .request_reload(Some(format!("{} upgrade", self.command)))
                .await
            {
                Ok(()) => "构建成功，宿主已受理热重载。请用 /bot-ls 确认新版状态。",
                Err(SdkError::Rejected(_)) => {
                    "构建成功，宿主拒绝重载。请检查 allow_self_reload 和插件状态。"
                }
                Err(_) => "构建成功，未取得重载回执。请先用 /bot-ls 核对状态。",
            },
        };
        if reply(format!("{}：{result}", self.package)).await.is_err() {
            host.warn("插件升级结果未取得消息回执，请查看 /bot-ls。");
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn upgrade_rejects_untrusted_and_malformed_requests_before_build() {
        struct Stub;
        impl ica_ext_sdk::HostServices for Stub {}
        let root = HostClient::new(std::sync::Arc::new(Stub));
        let host = root.scoped("demo".into(), None);
        let upgrade = Upgrade::new("/test", "demo-ext");
        for (content, admin, expected) in [
            ("/test upgrade git", false, "宿主管理员"),
            ("/test upgrade git --force", true, "用法"),
            ("/test upgrade", true, "未获自重载权限"),
        ] {
            let message = serde_json::from_value(serde_json::json!({
                "room_id":-1,"msg_id":"upgrade","sender_id":2,"sender_name":"test","role":"owner","content":content,"time_ms":10,
                "is_from_self":false,"is_admin":admin,"is_reply":false,"files":[]
            })).unwrap();
            let replies = std::cell::RefCell::new(Vec::new());
            assert!(
                upgrade
                    .handle_with(&host, &message, |reply| {
                        replies.borrow_mut().push(reply);
                        std::future::ready(Ok(()))
                    })
                    .await
            );
            let replies = replies.into_inner();
            assert_eq!(replies.len(), 1);
            assert_eq!(replies[0].reply_to.as_deref(), Some("upgrade"));
            assert!(replies[0].text.as_ref().unwrap().contains(expected));
        }
    }
}
