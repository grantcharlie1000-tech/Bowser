use super::*;
use crate::{
    sidebar::{SidebarError, SidebarKind},
    workspaces::WorkspaceId,
};
use customize_page::Action;
use protocol::ComposerMode;
use serde_json::json;

fn reorder<T: Copy + Eq>(ids: impl Iterator<Item = T>, id: T, before: Option<T>) -> usize {
    let remaining = ids.filter(|&v| v != id).collect::<Vec<_>>();
    remaining
        .iter()
        .position(|&v| Some(v) == before)
        .unwrap_or(remaining.len())
}

impl Browser {
    fn sidebar(&self) -> Result<SidebarConfig, String> {
        SidebarConfig::load(self.shared.profile.root()).map_err(|e| e.to_string())
    }

    pub(in crate::linux::browser) fn redraw_customize(&self) {
        let Some(view) = self.dock_view("customize") else {
            return;
        };
        let sidebar = match self.sidebar() {
            Ok(s) => s,
            Err(e) => return self.message(&e),
        };
        let model = self.model.borrow();
        let spaces = model
            .spaces
            .all()
            .iter()
            .map(|s| {
                (
                    s.id().0,
                    s.name().to_owned(),
                    s.icon(),
                    s.colour(),
                    s.tabs().len(),
                    s.id() == model.spaces.active_id(),
                )
            })
            .collect::<Vec<_>>();
        ui::send(&view, &[customize_page::snapshot(&sidebar, &spaces)])
    }

    fn update_sidebar(
        &self,
        change: impl FnOnce(&mut SidebarConfig) -> Result<(), SidebarError>,
    ) -> Result<(), String> {
        let mut s = self.sidebar()?;
        change(&mut s).map_err(|e| {
            match e {
                SidebarError::InvalidUrl => "Enter an HTTP or HTTPS address.",
                SidebarError::InvalidName => "Enter a name of up to 40 characters.",
                SidebarError::DuplicateUrl => "This app is already pinned.",
                SidebarError::TooMany => "The app list is full.",
                _ => "Could not update this app.",
            }
            .to_string()
        })?;
        s.save(self.shared.profile.root())
            .map_err(|e| e.to_string())?;
        for w in self.shared.windows.borrow().iter() {
            w.redraw_customize()
        }
        Ok(())
    }

    pub(super) fn customize_action(self: &Rc<Self>, f: PanelFields) {
        let Some(action) = customize_page::map_command(f) else {
            return;
        };
        let result = match action {
            Action::Visibility(k, on) => self.update_sidebar(|s| s.set_visible(k, on)),
            Action::AppRemove(id) => self.update_sidebar(|s| {
                s.remove_app_remembered(id);
                Ok(())
            }),
            Action::AppMove(id, before) => self.update_sidebar(|s| {
                let index = reorder(s.apps.iter().map(|a| a.id), id, before);
                s.reorder_app(id, index).map(|_| ())
            }),
            Action::WorkspaceDelete(id) => {
                if self.model.borrow().spaces.workspace_count() == 1 {
                    return self.message("Keep at least one workspace.");
                }
                return self.confirm(
                    "Delete this workspace and close its tabs?",
                    "Delete",
                    move |w| {
                        w.unsplit();
                        let mut model = w.model.borrow_mut();
                        let Ok(tabs) = model.spaces.remove_workspace(WorkspaceId(id)) else {
                            return;
                        };
                        for &tab in &tabs {
                            model.private.remove(&tab);
                            model.tabs.close(tab);
                        }
                        let next = model.spaces.active().active_tab();
                        model.select(next);
                        drop(model);
                        for tab in tabs {
                            w.remove_view(tab)
                        }
                        w.switch();
                        w.redraw_customize();
                    },
                );
            }
            Action::SwitchProfile => {
                self.close_dock();
                return self.navigate(
                    internal_page::InternalPage::Settings(Some(internal_page::Section::Profile))
                        .url(),
                );
            }
            Action::ClearAppData => {
                return self.confirm(
                    "Clear cookies, storage and cache for all pinned web apps?",
                    "Clear",
                    |w| w.clear_apps(),
                );
            }
            action => {
                let mut model = self.model.borrow_mut();
                let s = &mut model.spaces;
                match action {
                    Action::WorkspaceRename(id, name) => s.rename(WorkspaceId(id), &name),
                    Action::WorkspaceIcon(id, icon) => s.set_icon(WorkspaceId(id), icon),
                    Action::WorkspaceColour(id, c) => s.set_colour(WorkspaceId(id), c),
                    Action::WorkspaceMove(id, before) => {
                        let pos = reorder(s.all().iter().map(|s| s.id().0), id, before);
                        s.reorder(WorkspaceId(id), pos)
                    }
                    _ => return,
                }
                .map_err(|_| "Check the workspace name and try again.".into())
            }
        };
        if let Err(e) = result {
            self.message(&e)
        }
        self.changed();
        self.refresh_controls();
        self.redraw_customize();
    }

    pub(super) fn compose(self: &Rc<Self>, mode: ComposerMode, id: Option<u32>) {
        let mode = match mode {
            ComposerMode::WorkspaceNew => "workspace-new",
            ComposerMode::AppAdd => "app-add",
            ComposerMode::AppEdit => "app-edit",
        };
        let app = self
            .sidebar()
            .ok()
            .and_then(|s| s.apps.into_iter().find(|a| Some(a.id) == id));
        if id.is_some() && app.is_none() {
            return;
        }
        self.popup(340,225,move |w,v,cmd|{
            let mut name=app.as_ref().map_or_else(String::new,|a|a.name.clone());
            let mut url=app.as_ref().map_or_else(String::new,|a|a.url.clone());
            let mut error=None;
            match cmd{
                Command::Ready=>{}
                Command::PopupCompose{tok:1,name:n,url:u}=>{
                    name=n.trim().to_owned();
                    url=u.unwrap_or_default();
                    let result=if mode=="workspace-new"{
                        let added=w.model.borrow_mut().new_space(&name).is_some();
                        if added{w.switch();w.redraw_customize();Ok(())}
                        else{Err("Enter a unique workspace name.".to_owned())}
                    }else{
                        w.update_sidebar(|s|{
                            if let Some(id)=id{s.rename_app(id,&name)?;s.edit_url(id,&url)?;}
                            else{s.add_app(&name,&url)?;}
                            Ok(())
                        })
                    };
                    match result{Ok(())=>return w.close_popup(),Err(e)=>error=Some(e)}
                }
                _=>return
            }
            let mut msg=json!({"v":1,"t":"composer","kind":format!("composer:{mode}"),"mode":mode,"tok":1,"max":40,"name":name});
            if mode!="workspace-new"{msg["url"]=url.into()}
            if let Some(e)=error {msg["error"]=json!({"field":if e.contains("address"){"url"}else{"name"},"text":e})}
            ui::send(v,&[msg.to_string()]);
        });
    }

    pub(in crate::linux::browser) fn pinned_apps(&self) -> Vec<crate::sidebar::WebApp> {
        if self.private(self.active()) || self.shared.profile.is_guest() {
            return vec![];
        }
        self.sidebar()
            .ok()
            .filter(|s| s.is_visible(SidebarKind::Apps))
            .map(|s| s.apps)
            .unwrap_or_default()
    }
    fn app_session(&self, id: u32) -> Result<NetworkSession, String> {
        if let Some(session) = self.shared.app_sessions.borrow().get(&id) {
            return Ok(session.clone());
        }
        let path = self
            .shared
            .profile
            .root()
            .join("WebApps")
            .join(id.to_string());
        let session = engine::session(Some(&path))?;
        session.connect_download_started(|_, d| d.cancel());
        engine::tracking(&session, self.shared.settings.borrow().tracking_prevention);
        self.shared
            .app_sessions
            .borrow_mut()
            .insert(id, session.clone());
        Ok(session)
    }
    fn clear_apps(self: &Rc<Self>) {
        if self.dock_view("app").is_some() {
            self.close_dock()
        }
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=w)]
            self,
            async move {
                let Ok(s) = w.sidebar() else { return };
                for app in s.apps {
                    let Ok(session) = w.app_session(app.id) else {
                        return w.message("Could not open web app storage.");
                    };
                    let Some(manager) = session.website_data_manager() else {
                        return;
                    };
                    if let Err(e) = engine::clear(
                        &manager,
                        webkit6::WebsiteDataTypes::ALL,
                        glib::TimeSpan::from_seconds(0),
                    )
                    .await
                    {
                        return w.message(&e);
                    }
                }
                w.message("Web app data cleared.");
            }
        ));
    }

    pub(in crate::linux::browser) fn open_app(self: &Rc<Self>, id: u32) {
        let Some(app) = self.pinned_apps().into_iter().find(|a| a.id == id) else {
            return;
        };
        let network = match self.app_session(id) {
            Ok(s) => s,
            Err(e) => return self.message(&e),
        };
        let content = webkit6::UserContentManager::new();
        self.shared.site_protection(&content, false, &app.url);
        let v = WebView::builder()
            .user_content_manager(&content)
            .network_session(&network)
            .build();
        v.connect_permission_request(|_, request| {
            request.deny();
            true
        });
        engine::restrict(
            &v,
            None,
            glib::clone!(
                #[weak(rename_to=w)]
                self,
                move |_, url, gesture| if gesture {
                    w.open_link(url, true)
                }
            ),
        );
        self.close_dock();
        self.viewport.add_overlay(&v);
        self.dock.current.replace(Some(("app", v.clone())));
        self.panel_layout();
        v.load_uri(&app.url);
        v.grab_focus();
    }
}
