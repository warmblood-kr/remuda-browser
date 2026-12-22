use super::{LocalGui, WorkspaceTerminal};
use crate::theme::theme;
use crate::workspace::catalog::paired::PairedCatalog;
use crate::{MobileEvent, PairingCredentials};
use gpui::{
    div, prelude::*, px, rgb, App, Bounds, ClickEvent, Context, Entity, InteractiveElement, Pixels,
    Render, ScrollEvent, ScrollSource, StatefulInteractiveElement, Styled, Subscription,
    TextInputAction, TouchPhase, Window, WindowBounds, WindowOptions,
};
use gpui_kit::base::input::{InputEvent, InputState};
use remuda::{
    cluster::join_line::validate_endpoint,
    net::{
        join::{ClientNodeSessions, OperatorGateway},
        paired_workspace::{PairedConnection, PairedInvitation as Invitation, PairedProfile},
    },
    SystemWallClock,
};
use serde::{Deserialize, Serialize};
use std::{io, net::SocketAddr, sync::Arc, time::Instant};
use zeroize::Zeroizing;

const PROFILES_ACCOUNT: &str = "cluster-profiles-v1";

struct Pairing {
    credentials: Arc<dyn PairingCredentials>,
    platform: crate::platform::WorkspacePlatform,
    invite: Option<Invitation>,
    busy: bool,
    profiles: Profiles,
    form: Option<ClusterForm>,
    storage_available: bool,
    status: String,
    workspace: Option<Entity<LocalGui>>,
    actions: Option<SocketAddr>,
    confirming_removal: Option<SocketAddr>,
    swipe: Option<(SocketAddr, f32, f32)>,
}

struct ClusterForm {
    editing: Option<SocketAddr>,
    name: Entity<InputState>,
    endpoint: Entity<InputState>,
    _name_enter: Subscription,
    _endpoint_enter: Subscription,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Profiles {
    entries: Vec<Profile>,
    selected: Option<SocketAddr>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Profile {
    name: String,
    address: SocketAddr,
    issuer: Option<String>,
    #[serde(default)]
    public_key: Option<[u8; 32]>,
    #[serde(default)]
    credential_address: Option<SocketAddr>,
    #[serde(default)]
    standby: Option<OperatorGateway>,
    #[serde(default)]
    standby_fingerprint: Option<String>,
}

impl Profile {
    fn connector(&self, credentials: Arc<dyn PairingCredentials>) -> io::Result<PairedConnection> {
        let issuer = self
            .issuer
            .clone()
            .ok_or_else(|| io::Error::other("Pair this cluster first."))?;
        let issuer_key = self
            .public_key
            .ok_or_else(|| io::Error::other("Pair this cluster first."))?;
        let account = key_account(self.credential_address(), &issuer);
        Ok(PairedConnection::new(
            PairedProfile {
                address: self.address,
                issuer,
                issuer_key,
                standby: self.standby.clone(),
                standby_fingerprint: self.standby_fingerprint.clone(),
            },
            Arc::new(SystemWallClock::new()),
            move || missing_client_key(credentials.read(&account)?),
        ))
    }

    fn credential_address(&self) -> SocketAddr {
        self.credential_address.unwrap_or(self.address)
    }
}

impl Profiles {
    fn load(credentials: &dyn PairingCredentials) -> io::Result<Self> {
        match credentials.read(PROFILES_ACCOUNT)? {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            None => Ok(Self::default()),
        }
    }

    fn save(&self, credentials: &dyn PairingCredentials) -> io::Result<()> {
        credentials.write(PROFILES_ACCOUNT, &serde_json::to_vec(self)?)
    }

    fn selected(&self) -> Option<&Profile> {
        self.entries
            .iter()
            .find(|entry| Some(entry.address) == self.selected)
    }
}

#[cfg(target_os = "android")]
pub(crate) fn import_paired_profile(
    credentials: &dyn PairingCredentials,
    profile: PairedProfile,
    key: &[u8],
) -> io::Result<()> {
    if credentials.read(PROFILES_ACCOUNT)?.is_some() {
        return Ok(());
    }
    if key.len() != 32 {
        return Err(io::Error::other("Invalid saved client key."));
    }
    let address = profile.address;
    let account = key_account(address, &profile.issuer);
    credentials.write(&account, key)?;
    Profiles {
        entries: vec![Profile {
            name: address.to_string(),
            address,
            issuer: Some(profile.issuer),
            public_key: Some(profile.issuer_key),
            credential_address: Some(address),
            standby: profile.standby,
            standby_fingerprint: profile.standby_fingerprint,
        }],
        selected: Some(address),
    }
    .save(credentials)
}

pub(super) fn open(
    cx: &mut App,
    bounds: Bounds<Pixels>,
    events: async_channel::Receiver<MobileEvent>,
    credentials: Arc<dyn PairingCredentials>,
    platform: crate::platform::WorkspacePlatform,
) {
    crate::widgets::init_kit(cx);
    platform.initialize_notifications();
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        move |window, cx| {
            super::apply_theme(window, cx);
            cx.new(|cx| {
                cx.spawn_in(window, async move |view, cx| {
                    while let Ok(event) = events.recv().await {
                        if view
                            .update_in(cx, |view: &mut Pairing, window, cx| {
                                view.handle_event(event, window, cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                let (profiles, storage_available, status) = match Profiles::load(&*credentials) {
                    Ok(profiles) => (profiles, true, String::new()),
                    Err(error) => (
                        Profiles::default(),
                        false,
                        format!("Could not load saved clusters. {error}"),
                    ),
                };
                Pairing {
                    credentials,
                    platform,
                    profiles,
                    storage_available,
                    status,
                    invite: None,
                    busy: false,
                    form: None,
                    workspace: None,
                    actions: None,
                    confirming_removal: None,
                    swipe: None,
                }
            })
        },
    );
    super::activate_when_opened(cx, opening, |cx, error| {
        eprintln!("remuda gui: cannot open cluster pairing: {error}");
        cx.quit();
    });
}

impl Pairing {
    fn handle_event(&mut self, event: MobileEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match event {
            MobileEvent::OpenUrl(url) => {
                if let Ok(invite) = Invitation::decode_browser_link(&url) {
                    self.show_invitation(invite, cx);
                }
            }
            MobileEvent::ScannedInvitation(invite) => self.show_invitation(invite, cx),
            #[cfg(target_os = "android")]
            MobileEvent::ViewportChanged => cx.notify(),
            #[cfg(target_os = "android")]
            MobileEvent::Back => {
                if self.busy {
                    return;
                }
                if let Some(workspace) = &self.workspace {
                    workspace.update(cx, |workspace, cx| workspace.navigate_back(_window, cx));
                    return;
                }
                self.invite = None;
                self.form = None;
                self.actions = None;
                self.confirming_removal = None;
                _window.dismiss_virtual_keyboard();
                cx.notify();
            }
        }
    }

    fn show_invitation(&mut self, invite: Invitation, cx: &mut Context<Self>) {
        if !self.busy {
            self.invite = Some(invite);
            self.status.clear();
            cx.notify();
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        self.invite = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .and_then(|text| Invitation::decode(text.trim()).ok());
        self.status = if self.invite.is_some() {
            String::new()
        } else {
            "The clipboard does not contain a Remuda client invitation.".into()
        };
        cx.notify();
    }

    fn save_profiles(&mut self, profiles: Profiles) -> io::Result<()> {
        profiles.save(&*self.credentials)?;
        self.profiles = profiles;
        Ok(())
    }

    fn open_cluster(&mut self, address: SocketAddr, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.actions = None;
        self.confirming_removal = None;
        let mut profiles = self.profiles.clone();
        profiles.selected = Some(address);
        self.invite = None;
        if let Err(error) = self.save_profiles(profiles) {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        if self
            .profiles
            .selected()
            .is_some_and(|entry| entry.public_key.is_some())
        {
            self.connect(window, cx);
        } else {
            self.status =
                "Scan a client invitation for this peer address, or paste one below.".into();
            cx.notify();
        }
    }

    fn show_row_actions(&mut self, address: SocketAddr, cx: &mut Context<Self>) {
        if !self.busy {
            self.actions = Some(address);
            self.confirming_removal = None;
            cx.notify();
        }
    }

    fn row_swipe(&mut self, address: SocketAddr, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.busy || event.source != ScrollSource::Touch {
            return;
        }
        if event.touch_phase == TouchPhase::Cancelled {
            self.swipe = None;
            return;
        }
        if event.touch_phase == TouchPhase::Started {
            self.swipe = Some((address, 0., 0.));
        }
        let Some((row, horizontal, vertical)) = &mut self.swipe else {
            return;
        };
        if *row != address {
            return;
        }
        let delta = event.delta.pixel_delta(px(20.));
        *horizontal += f32::from(delta.x);
        *vertical += f32::from(delta.y).abs();
        let swipe = *horizontal < -44. && -*horizontal > *vertical * 1.5;
        if event.touch_phase == TouchPhase::Ended {
            self.swipe = None;
            if swipe {
                self.show_row_actions(address, cx);
                cx.stop_propagation();
            }
        }
    }

    fn open_form(&mut self, profile: Option<Profile>, window: &mut Window, cx: &mut Context<Self>) {
        let editing = profile.as_ref().map(|entry| entry.address);
        let label = profile.map(|entry| entry.name).unwrap_or_default();
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. Home")
                .default_value(label)
                .input_action(TextInputAction::Next)
        });
        let endpoint = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. 192.168.100.110:7441")
                .default_value(
                    editing
                        .map(|address| address.to_string())
                        .unwrap_or_default(),
                )
                .input_action(TextInputAction::Done)
        });
        let next = endpoint.downgrade();
        let name_enter = cx.subscribe_in(&name, window, move |_, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let _ = next.update(cx, |input, cx| input.focus(window, cx));
            }
        });
        let endpoint_enter = cx.subscribe_in(&endpoint, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add(cx);
                if this.form.is_none() {
                    window.dismiss_virtual_keyboard();
                }
            }
        });
        self.status.clear();
        self.form = Some(ClusterForm {
            editing,
            name,
            endpoint,
            _name_enter: name_enter,
            _endpoint_enter: endpoint_enter,
        });
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref() else {
            return;
        };
        let editing = form.editing;
        let name = form.name.read(cx).value().trim().to_owned();
        let endpoint = form.endpoint.read(cx).value();
        let endpoint = endpoint.trim();
        let address = endpoint.parse::<SocketAddr>().or_else(|_| {
            endpoint
                .parse::<std::net::IpAddr>()
                .map(|ip| SocketAddr::new(ip, 7441))
        });
        let Ok(address) = address else {
            self.status =
                "Enter the issuer’s LAN or VPN IP address, optionally followed by a port.".into();
            cx.notify();
            return;
        };
        if validate_endpoint(address).is_err() || name.chars().count() > 80 {
            self.status = "Use a valid issuer address and a name up to 80 characters.".into();
            cx.notify();
            return;
        }
        let mut profiles = self.profiles.clone();
        if profiles
            .entries
            .iter()
            .any(|profile| profile.address == address && Some(profile.address) != editing)
        {
            self.status = "That endpoint is already saved.".into();
        } else {
            let name = if name.is_empty() {
                address.to_string()
            } else {
                name
            };
            if let Some(profile) = profiles
                .entries
                .iter_mut()
                .find(|profile| Some(profile.address) == editing)
            {
                if profile.issuer.is_some() {
                    profile.credential_address = Some(profile.credential_address());
                }
                profile.name = name;
                profile.address = address;
            } else {
                profiles.entries.push(Profile {
                    name,
                    address,
                    issuer: None,
                    public_key: None,
                    credential_address: None,
                    standby: None,
                    standby_fingerprint: None,
                });
            }
            profiles.selected = Some(address);
            match self.save_profiles(profiles) {
                Ok(()) => {
                    self.form = None;
                    self.status.clear();
                }
                Err(error) => self.status = error.to_string(),
            }
        }
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(invite) = self.invite.take() else {
            return;
        };
        if !self.storage_available {
            return;
        }
        let standby_fingerprint = match &invite {
            Invitation::Operator(invite) => Some(invite.standby_fingerprint.clone()),
            Invitation::Client(_) => None,
        };
        let address = invite.issuer().issuer_addr;
        let issuer = invite.issuer().issuer_fingerprint.clone();
        let public_key = invite.issuer().issuer_static_pubkey;
        let mut profiles = self.profiles.clone();
        if let Some(entry) = profiles
            .entries
            .iter()
            .find(|entry| entry.address == address)
        {
            if entry
                .issuer
                .as_ref()
                .is_some_and(|previous| previous != &issuer)
            {
                self.status =
                    "This address is paired with a different key. Remove the old key first.".into();
                cx.notify();
                return;
            }
        } else {
            profiles.entries.push(Profile {
                name: address.to_string(),
                address,
                issuer: None,
                public_key: None,
                credential_address: None,
                standby: None,
                standby_fingerprint: None,
            });
        }
        let credential_address = profiles
            .entries
            .iter()
            .find(|entry| entry.address == address)
            .map_or(address, Profile::credential_address);
        if profiles.entries.iter().any(|entry| {
            entry.address != address
                && entry.credential_address() == credential_address
                && entry.issuer.as_deref() == Some(issuer.as_str())
        }) {
            self.status = "This invitation belongs to another saved connection. Edit that connection to use this address.".into();
            cx.notify();
            return;
        }
        if let Some(entry) = profiles
            .entries
            .iter_mut()
            .find(|entry| entry.address == address)
        {
            entry.issuer = Some(issuer);
        }
        self.form = None;
        profiles.selected = Some(address);
        if let Err(error) = self.save_profiles(profiles) {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        self.busy = true;
        self.status = "Pairing…".into();
        let credentials = self.credentials.clone();
        let pairing = cx
            .background_executor()
            .spawn(async move { redeem(&invite, credential_address, &*credentials) });
        cx.spawn(async move |view, cx| {
            let outcome = pairing.await;
            let _ = view.update(cx, |view, cx| {
                view.busy = false;
                view.status = match outcome {
                    Ok(standby) => {
                        let ready = standby.is_some();
                        let mut profiles = view.profiles.clone();
                        if let Some(entry) = profiles
                            .entries
                            .iter_mut()
                            .find(|entry| entry.address == address)
                        {
                            entry.public_key = Some(public_key);
                            entry.standby = standby;
                            entry.standby_fingerprint = standby_fingerprint.clone();
                        }
                        match view.save_profiles(profiles) {
                            Ok(()) if ready => {
                                "Paired. Standby gateway is ready for read access.".into()
                            }
                            Ok(()) => "Paired with the issuing node.".into(),
                            Err(error) => {
                                format!("Paired, but could not save the connection. {error}")
                            }
                        }
                    }
                    Err(error) => format!("Pairing failed. {error}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.profiles.selected().cloned() else {
            return;
        };
        let address = profile.address;
        self.busy = true;
        self.status = "Connecting…".into();
        let credentials = self.credentials.clone();
        let listing = cx.background_executor().spawn(async move {
            let connection = profile.connector(credentials)?;
            let nodes = connection.list()?;
            Ok::<_, io::Error>((connection, nodes))
        });
        let handle = window.window_handle();
        cx.spawn(async move |view, cx| {
            let result = listing.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.busy = false;
                    match result {
                        Ok((connection, nodes)) => {
                            view.workspace = Some(cx.new(|cx| {
                                paired_browser(connection, nodes, view.platform, window, cx)
                            }));
                            view.status.clear();
                        }
                        Err(error) => {
                            eprintln!("remuda Browser: cluster open at {address}: {error}");
                            if view.form.is_none()
                                && view
                                    .profiles
                                    .selected()
                                    .is_some_and(|p| p.address == address)
                                && remuda::workspace::presentation_policy::Navigation::ConnectFailed
                                    .choose()
                            {
                                view.open_form(view.profiles.selected().cloned(), window, cx);
                            }
                            view.status = format!("Could not open cluster. {error}");
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn remove(&mut self, address: SocketAddr, forget_profile: bool, cx: &mut Context<Self>) {
        let Some(entry) = self
            .profiles
            .entries
            .iter()
            .find(|entry| entry.address == address)
        else {
            return;
        };
        self.actions = None;
        self.confirming_removal = None;
        let removed = entry.issuer.as_ref().map_or(Ok(()), |issuer| {
            self.credentials
                .remove(&key_account(entry.credential_address(), issuer))
        });
        self.status = match removed {
            Ok(()) => {
                let mut profiles = self.profiles.clone();
                if forget_profile {
                    profiles.entries.retain(|entry| entry.address != address);
                    if profiles.selected == Some(address) {
                        profiles.selected = profiles.entries.first().map(|entry| entry.address);
                    }
                } else if let Some(entry) = profiles
                    .entries
                    .iter_mut()
                    .find(|entry| entry.address == address)
                {
                    entry.issuer = None;
                    entry.public_key = None;
                    entry.credential_address = None;
                }
                match self.save_profiles(profiles) {
                    Ok(()) => String::new(),
                    Err(error) => format!("Could not save the cluster list. {error}"),
                }
            }
            Err(error) => format!("Could not remove the client key. {error}"),
        };
        cx.notify();
    }
}

impl Pairing {
    fn cluster_row(&self, profile: &Profile, cx: &mut Context<Self>) -> impl IntoElement {
        let address = profile.address;
        let paired = profile.public_key.is_some();
        let has_key = profile.issuer.is_some();
        let actions_open = self.actions == Some(address);
        let confirming = self.confirming_removal == Some(address);
        let label = profile.name.clone();
        div()
            .id(gpui::SharedString::from(address.to_string()))
            .rounded_md()
            .bg(rgb(theme().surface))
            .child(
                div()
                    .id("cluster-row-main")
                    .relative()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .child(
                        div()
                            .id("open-cluster")
                            .flex_1()
                            .min_w_0()
                            .p_1()
                            .child(div().truncate().child(label))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme().muted))
                                    .child(format!(
                                        "{address} · {}",
                                        if paired { "Paired" } else { "Needs pairing" },
                                    )),
                            )
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                if event.is_secondary() {
                                    this.show_row_actions(address, cx);
                                } else {
                                    this.open_cluster(address, window, cx);
                                }
                            }))
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(move |this, _, _, cx| {
                                    this.show_row_actions(address, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .on_scroll(cx.listener(move |this, event, _, cx| {
                                this.row_swipe(address, event, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("cluster-actions")
                            .aria_label("Cluster actions")
                            .aria_expanded(actions_open)
                            .size(px(44.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xl()
                            .text_color(rgb(theme().info))
                            .child("⋯")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.actions == Some(address) {
                                    this.actions = None;
                                    this.confirming_removal = None;
                                    cx.notify();
                                } else {
                                    this.show_row_actions(address, cx);
                                }
                            })),
                    ),
            )
            .when(actions_open && !confirming, |row| {
                row.child(
                    div()
                        .flex()
                        .gap_2()
                        .px_2()
                        .pb_2()
                        .child(control("edit-cluster", "Edit").on_click(cx.listener(
                            move |this, _, window, cx| {
                                let profile = this
                                    .profiles
                                    .entries
                                    .iter()
                                    .find(|entry| entry.address == address)
                                    .cloned();
                                this.actions = None;
                                this.open_form(profile, window, cx);
                            },
                        )))
                        .child(
                            control(
                                "remove-cluster-action",
                                if has_key {
                                    "Remove Key"
                                } else {
                                    "Remove Cluster"
                                },
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.confirming_removal = Some(address);
                                    cx.notify();
                                },
                            )),
                        ),
                )
            })
            .when(confirming, |row| {
                row.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .px_2()
                        .pb_2()
                        .child(if has_key {
                            "Remove the client key from this device? You’ll need to pair again."
                        } else {
                            "Remove this saved cluster from this device?"
                        })
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(control("cancel-remove", "Cancel").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.confirming_removal = None;
                                        cx.notify();
                                    },
                                )))
                                .child(
                                    control("confirm-remove", "Remove")
                                        .text_color(rgb(theme().danger))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove(address, !has_key, cx)
                                        })),
                                ),
                        ),
                )
            })
    }
}

impl Render for Pairing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.platform.viewport(window);
        let root = div()
            .id("cluster-screen")
            .bg(rgb(theme().bg))
            .text_color(rgb(theme().fg))
            .w(visible.size.width)
            .ml(visible.origin.x)
            .mt(visible.origin.y)
            .h(visible.size.height)
            .overflow_y_scroll()
            .px(px(24.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap_3();
        if let Some(invite) = &self.invite {
            let name = self
                .profiles
                .entries
                .iter()
                .find(|profile| profile.address == invite.issuer().issuer_addr)
                .map(|profile| profile.name.as_str());
            return root
                .child(div().text_xl().child("Pair Cluster"))
                .child(match name {
                    Some(name) => format!("Saved cluster: {name}"),
                    None => "This invitation will add a new saved cluster.".into(),
                })
                .child(format!("Peer address: {}", invite.issuer().issuer_addr))
                .child(invite.issuer().issuer_fingerprint.clone())
                .child("Compare this fingerprint with the one shown on the issuing node.")
                .child(
                    control("confirm-issuer", "Fingerprint matches · Pair")
                        .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                )
                .child(control("cancel-issuer", "Cancel").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.invite = None;
                        cx.notify();
                    },
                )));
        }
        if let Some(workspace) = &self.workspace {
            let name = self
                .profiles
                .selected()
                .map(|profile| profile.name.clone())
                .unwrap_or_default();
            return root
                .px_0()
                .py_0()
                .gap_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .h(px(34.))
                        .gap_2()
                        .px_2()
                        .bg(rgb(theme().panel))
                        .child(
                            div()
                                .id("back-to-clusters")
                                .h_full()
                                .flex()
                                .flex_none()
                                .items_center()
                                .px_2()
                                .text_sm()
                                .text_color(rgb(theme().info))
                                .child("‹ Clusters")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.workspace = None;
                                    this.status.clear();
                                    window.dismiss_virtual_keyboard();
                                    cx.notify();
                                })),
                        )
                        .child(div().min_w_0().truncate().text_sm().child(name)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .child(workspace.clone()),
                );
        }
        if let Some(form) = &self.form {
            return root
                .child(
                    div()
                        .text_xl()
                        .flex_none()
                        .child(if form.editing.is_some() {
                            "Edit Cluster"
                        } else {
                            "Add Cluster"
                        }),
                )
                .child(
                    div()
                        .id("cluster-name")
                        .flex_none()
                        .child("Name")
                        .child(input_field("cluster-name-input", &form.name)),
                )
                .child(
                    div()
                        .id("cluster-endpoint")
                        .flex_none()
                        .child("Issuer address (LAN or VPN IP and optional port)")
                        .child(input_field("cluster-peer-input", &form.endpoint)),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap_3()
                        .child(
                            control("save-cluster", "Save Cluster").on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.add(cx);
                                    if this.form.is_none() {
                                        window.dismiss_virtual_keyboard();
                                    }
                                },
                            )),
                        )
                        .child(control("cancel-cluster", "Cancel").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.form = None;
                                this.status.clear();
                                window.dismiss_virtual_keyboard();
                                cx.notify();
                            },
                        ))),
                )
                .when(!self.status.is_empty(), |root| {
                    root.child(div().flex_none().child(self.status.clone()))
                });
        }
        root.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(div().text_xl().child("Clusters"))
                .when(!self.busy && self.storage_available, |header| {
                    header.child(
                        div()
                            .id("add-cluster")
                            .aria_label("Add Cluster")
                            .size(px(44.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xl()
                            .rounded_md()
                            .bg(rgb(theme().selected))
                            .child("+")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_form(None, window, cx)),
                            ),
                    )
                }),
        )
        .child(
            div().id("cluster-list").flex().flex_col().gap_2().children(
                self.profiles
                    .entries
                    .iter()
                    .map(|profile| self.cluster_row(profile, cx)),
            ),
        )
        .when(!self.busy && self.storage_available, |root| {
            root.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when_some(self.platform.scan_invitation, |actions, scan| {
                        actions.child(
                            control("scan-invitation", "Scan QR")
                                .aria_label("Scan invitation QR code")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.status =
                                        scan(window).err().map_or_else(String::new, |error| {
                                            format!("Could not open the camera. {error}")
                                        });
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        control("paste-invitation", "Paste Invitation")
                            .on_click(cx.listener(|this, _, _, cx| this.paste(cx))),
                    ),
            )
        })
        .when(!self.status.is_empty(), |root| {
            root.child(self.status.clone())
        })
    }
}

fn paired_browser(
    connection: PairedConnection,
    nodes: Vec<ClientNodeSessions>,
    platform: crate::platform::WorkspacePlatform,
    window: &mut Window,
    cx: &mut Context<LocalGui>,
) -> LocalGui {
    let mut catalog = PairedCatalog::new(connection.clone(), Instant::now());
    let initial = catalog.observe(nodes);
    let mut gui = LocalGui::with_components(
        platform.inside_usable_viewport(),
        WorkspaceTerminal::paired(connection.clone()),
        Box::new(catalog),
        Some(Arc::new(connection.clone())),
    );
    gui.configure_operator_inbox(remuda::workspace::inbox::PairedInbox(connection.clone()));
    gui.notifications
        .connect(super::events::Connection::Paired(connection.clone()));
    let focus = cx.focus_handle();
    gui.live_focus = Some(focus.clone());
    gui.documents =
        Some(cx.new(|cx| crate::document::browser::Browser::paired(connection, focus, cx)));
    let effects = gui.catalog_state.apply_batch(initial);
    gui.apply_catalog_effects(effects);
    gui.start_refresh(window.window_handle(), cx);
    gui
}

fn input_field(id: &'static str, state: &Entity<InputState>) -> impl IntoElement {
    let input = state.clone();
    div()
        .id(id)
        .bg(rgb(theme().surface))
        .rounded_md()
        .p_2()
        .on_click(move |_, window, cx| {
            input.update(cx, |state, cx| state.focus(window, cx));
            window.request_virtual_keyboard();
        })
        .child(crate::widgets::editing::text_field(state, true))
}

fn control(id: &'static str, title: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .rounded_md()
        .px_4()
        .py_3()
        .bg(rgb(theme().selected))
        .child(title)
}

fn redeem(
    invite: &Invitation,
    credential_address: SocketAddr,
    credentials: &dyn PairingCredentials,
) -> io::Result<Option<OperatorGateway>> {
    let issuer = &invite.issuer().issuer_fingerprint;
    let account = key_account(credential_address, issuer);
    let key = client_key(&account, credentials)?;
    invite.redeem(issuer, &key, &SystemWallClock::new())
}

fn client_key(
    account: &str,
    credentials: &dyn PairingCredentials,
) -> io::Result<Zeroizing<Vec<u8>>> {
    if let Some(key) = credentials.read(account)? {
        return missing_client_key(Some(key));
    }
    let key = remuda::cluster::membership::join::generate_client_key()?;
    credentials.write(account, &key)?;
    Ok(key)
}

fn missing_client_key(key: Option<Zeroizing<Vec<u8>>>) -> io::Result<Zeroizing<Vec<u8>>> {
    let key = key.ok_or_else(|| io::Error::other("Saved client key is unavailable."))?;
    if key.len() != 32 {
        return Err(io::Error::other("Invalid saved client key."));
    }
    Ok(key)
}

fn key_account(address: SocketAddr, issuer: &str) -> String {
    format!("{address}/{issuer}")
}
