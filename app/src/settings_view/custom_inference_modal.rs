use ::ai::api_keys::{
    CustomEndpoint, CustomEndpointSchema, normalize_models_list_url, validate_custom_endpoint_url,
};
use warp_core::channel::ChannelState;
use warp_core::ui::appearance::{Appearance, AppearanceEvent};
use warp_core::ui::icons::Icon;
use warp_editor::editor::NavigationKey;
use warpui::elements::{
    Border, ChildView, ClippedScrollStateHandle, ClippedScrollable, ConstrainedBox, Container,
    CornerRadius, CrossAxisAlignment, Empty, Expanded, Flex, MainAxisSize, MouseStateHandle,
    ParentElement, Radius, SavePosition, ScrollTarget, ScrollToPositionMode, ScrollbarWidth,
    Shrinkable, Stack, Text,
};
use warpui::fonts::FamilyId;
use warpui::ui_components::button::ButtonVariant;
use warpui::ui_components::components::{Coords, UiComponent, UiComponentStyles};
use warpui::units::Pixels;
use warpui::{
    AppContext, Element, Entity, SingletonEntity, TypedActionView, View, ViewContext, ViewHandle,
};

use crate::editor::{
    EditorView, Event as EditorEvent, PropagateAndNoOpNavigationKeys, SingleLineEditorOptions,
    TextOptions,
};
use crate::modal::{Modal, ModalViewState};
use crate::view_components::action_button::{ActionButton, DangerSecondaryTheme};
use crate::view_components::dropdown::DropdownEvent;
use crate::view_components::{Dropdown, DropdownItem};

const LABEL_FONT_SIZE: f32 = 12.;
const INPUT_WIDTH: f32 = 480.;
const ENDPOINT_NAME_SCROLL_POSITION_ID: &str = "custom_endpoint_name";
const ENDPOINT_URL_SCROLL_POSITION_ID: &str = "custom_endpoint_url";
const API_KEY_SCROLL_POSITION_ID: &str = "custom_endpoint_api_key";
const ACTIONS_POSITION_ID: &str = "custom_endpoint_actions";

const MODEL_ROW_SPACING: f32 = 16.;
const REMOVE_MODEL_BUTTON_SPACING: f32 = 8.;
const REMOVE_MODEL_BUTTON_COL_WIDTH: f32 = 20.;
const MODAL_SCROLLBAR_WIDTH: f32 = 4.;
// Right margin shared by the scrollable content and the (non-scrollable) actions
// row. It includes the overlayed scrollbar width so the scrollable content's right
// edge (e.g. the remove-model "X" buttons) lines up with the Save/Cancel buttons,
// which have no scrollbar.
const SCROLL_CONTENT_RIGHT_MARGIN: f32 = 24. + MODAL_SCROLLBAR_WIDTH;
const MODEL_INPUT_WIDTH: f32 = (INPUT_WIDTH - MODEL_ROW_SPACING) / 2.;
fn model_row_scroll_position_id(index: usize) -> String {
    format!("custom_endpoint_model_row_{index}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomEndpointModalEvent {
    Close,
    AddEndpoint {
        name: String,
        url: String,
        api_key: String,
        schema: CustomEndpointSchema,
        models: Vec<(String, Option<String>, Option<String>)>,
    },
    SaveEndpoint {
        index: usize,
        name: String,
        url: String,
        api_key: String,
        schema: CustomEndpointSchema,
        models: Vec<(String, Option<String>, Option<String>)>,
    },
    RemoveEndpoint {
        index: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointPreset {
    DeepSeek,
    OpenAiRelay,
    AnthropicRelay,
    Ollama,
    LmStudio,
}

impl EndpointPreset {
    const ALL: [Self; 5] = [
        Self::DeepSeek,
        Self::OpenAiRelay,
        Self::AnthropicRelay,
        Self::Ollama,
        Self::LmStudio,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::DeepSeek => "DeepSeek",
            Self::OpenAiRelay => "OpenAI Relay",
            Self::AnthropicRelay => "Anthropic Relay",
            Self::Ollama => "Ollama",
            Self::LmStudio => "LM Studio",
        }
    }

    fn defaults(
        self,
    ) -> (
        &'static str,
        &'static str,
        CustomEndpointSchema,
        &'static [(&'static str, &'static str)],
    ) {
        match self {
            Self::DeepSeek => (
                "DeepSeek",
                "https://api.deepseek.com/v1",
                CustomEndpointSchema::OpenaiChatCompletions,
                &[
                    ("deepseek-chat", "DeepSeek Chat"),
                    ("deepseek-reasoner", "DeepSeek Reasoner"),
                ],
            ),
            Self::OpenAiRelay => (
                "Relay (OpenAI)",
                "https://your-relay.example.com/v1",
                CustomEndpointSchema::OpenaiChatCompletions,
                &[],
            ),
            Self::AnthropicRelay => (
                "Relay (Anthropic)",
                "https://your-relay.example.com",
                CustomEndpointSchema::AnthropicMessages,
                &[],
            ),
            Self::Ollama => (
                "Ollama",
                "http://localhost:11434/v1",
                CustomEndpointSchema::OpenaiChatCompletions,
                &[],
            ),
            Self::LmStudio => (
                "LM Studio",
                "http://localhost:1234/v1",
                CustomEndpointSchema::OpenaiChatCompletions,
                &[],
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomEndpointModalAction {
    Cancel,
    Save,
    AddModel,
    RemoveModel(usize),
    RemoveEndpoint,
    SetSchema(CustomEndpointSchema),
    ApplyPreset(EndpointPreset),
    FetchModels,
}

struct ModelRow {
    name_editor: ViewHandle<EditorView>,
    alias_editor: ViewHandle<EditorView>,
    remove_mouse_state: MouseStateHandle,
    config_key: Option<String>,
}

pub struct CustomEndpointModal {
    endpoint_name_editor: ViewHandle<EditorView>,
    endpoint_url_editor: ViewHandle<EditorView>,
    api_key_editor: ViewHandle<EditorView>,
    schema_dropdown: ViewHandle<Dropdown<CustomEndpointModalAction>>,
    schema: CustomEndpointSchema,
    model_rows: Vec<ModelRow>,
    cancel_button_mouse_state: MouseStateHandle,
    save_button_mouse_state: MouseStateHandle,
    add_model_button_mouse_state: MouseStateHandle,
    fetch_models_button_mouse_state: MouseStateHandle,
    preset_button_mouse_states: [MouseStateHandle; 5],
    fetch_models_in_flight: bool,
    fetch_models_status: Option<(String, bool)>,
    remove_endpoint_button: ViewHandle<ActionButton>,
    editing_index: Option<usize>,
    url_has_error: bool,
    scroll_state: ClippedScrollStateHandle,
}

impl CustomEndpointModal {
    pub fn new(
        endpoint: Option<&CustomEndpoint>,
        editing_index: Option<usize>,
        ctx: &mut ViewContext<Self>,
    ) -> Self {
        // Editor text colors are snapshotted at construction via
        // `text_colors_override`, so refresh them whenever the theme changes.
        ctx.subscribe_to_model(&Appearance::handle(ctx), |me, _, event, ctx| {
            if let AppearanceEvent::ThemeChanged = event {
                me.update_editor_text_colors(ctx);
            }
        });
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));

        let endpoint_name_text_colors = text_colors.clone();
        let endpoint_name_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(endpoint_name_text_colors.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g., Zach's external models", ctx);
            if let Some(ep) = endpoint {
                editor.set_buffer_text(&ep.name, ctx);
            }
            editor
        });

        let endpoint_url_text_colors = text_colors.clone();
        let endpoint_url_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(endpoint_url_text_colors.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text(
                if ChannelState::is_local_only() {
                    "e.g., https://relay.example.com/v1 or http://localhost:11434/v1"
                } else {
                    "Please include 'https://'"
                },
                ctx,
            );
            if let Some(ep) = endpoint {
                editor.set_buffer_text(&ep.url, ctx);
            }
            editor
        });

        let api_key_text_colors = text_colors.clone();
        let api_key_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                is_password: true,
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(api_key_text_colors.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g., sk-...", ctx);
            if let Some(ep) = endpoint {
                editor.set_buffer_text(&ep.api_key, ctx);
            }
            editor
        });

        let schema = endpoint.map(|endpoint| endpoint.schema).unwrap_or_default();
        let schema_dropdown = ctx.add_typed_action_view(|ctx| {
            let mut dropdown = Dropdown::new(ctx);
            // Render the popup externally on the outermost Stack so it paints
            // after all form content and appears on top.
            dropdown.set_render_popup_externally(true, ctx);
            dropdown.set_match_menu_width_to_top_bar(true, ctx);
            dropdown.set_items(
                [
                    CustomEndpointSchema::OpenaiChatCompletions,
                    CustomEndpointSchema::OpenaiResponses,
                    CustomEndpointSchema::AnthropicMessages,
                ]
                .into_iter()
                .map(|schema| {
                    DropdownItem::new(
                        schema.display_name(),
                        CustomEndpointModalAction::SetSchema(schema),
                    )
                })
                .collect(),
                ctx,
            );
            dropdown
        });
        // Re-render the modal body when the schema dropdown opens or closes so
        // we can add/remove the popup on the outer Stack.
        ctx.subscribe_to_view(&schema_dropdown, |_, _, event, ctx| match event {
            DropdownEvent::ToggleExpanded | DropdownEvent::Close => ctx.notify(),
        });
        schema_dropdown.update(ctx, |dropdown, ctx| {
            dropdown.set_selected_by_name(schema.display_name(), ctx);
        });
        let mut model_rows = Vec::new();
        if let Some(ep) = endpoint {
            for model in &ep.models {
                model_rows.push(Self::create_model_row(
                    Some(&model.name),
                    model.alias.as_deref(),
                    Some(model.config_key.clone()),
                    font_family,
                    &text_colors,
                    ctx,
                ));
            }
        }
        if model_rows.is_empty() {
            model_rows.push(Self::create_model_row(
                None,
                None,
                None,
                font_family,
                &text_colors,
                ctx,
            ));
        }

        ctx.subscribe_to_view(&endpoint_name_editor, |me, _, event, ctx| {
            me.handle_endpoint_name_event(event, ctx);
        });
        ctx.subscribe_to_view(&endpoint_url_editor, |me, _, event, ctx| {
            me.handle_endpoint_url_event(event, ctx);
        });
        // Validate initial URL (if any) so the error state is accurate on open.
        let initial_url = endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        let url_has_error = !initial_url.trim().is_empty() && validate_url(&initial_url).is_err();
        ctx.subscribe_to_view(&api_key_editor, |me, _, event, ctx| {
            me.handle_api_key_event(event, ctx);
        });
        for row in &model_rows {
            let name_editor = row.name_editor.clone();
            ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            let alias_editor = row.alias_editor.clone();
            ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
        }
        let remove_endpoint_button = ctx.add_typed_action_view(|_| {
            ActionButton::new("Remove", DangerSecondaryTheme)
                .with_icon(Icon::Trash)
                .on_click(|ctx| {
                    ctx.dispatch_typed_action(CustomEndpointModalAction::RemoveEndpoint);
                })
        });

        Self {
            endpoint_name_editor,
            endpoint_url_editor,
            api_key_editor,
            schema_dropdown,
            schema,
            model_rows,
            cancel_button_mouse_state: Default::default(),
            save_button_mouse_state: Default::default(),
            add_model_button_mouse_state: Default::default(),
            fetch_models_button_mouse_state: Default::default(),
            preset_button_mouse_states: Default::default(),
            fetch_models_in_flight: false,
            fetch_models_status: None,
            remove_endpoint_button,
            editing_index,
            url_has_error,
            scroll_state: Default::default(),
        }
    }

    fn create_model_row(
        name: Option<&str>,
        alias: Option<&str>,
        config_key: Option<String>,
        font_family: FamilyId,
        text_colors: &crate::editor::TextColors,
        ctx: &mut ViewContext<Self>,
    ) -> ModelRow {
        let tc = text_colors.clone();
        let name_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(tc.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g., GLM-5-FP8", ctx);
            if let Some(n) = name {
                editor.set_buffer_text(n, ctx);
            }
            editor
        });

        let tc = text_colors.clone();
        let alias_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(tc.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g., GLM-5", ctx);
            if let Some(a) = alias {
                editor.set_buffer_text(a, ctx);
            }
            editor
        });

        ModelRow {
            name_editor,
            alias_editor,
            remove_mouse_state: Default::default(),
            config_key,
        }
    }

    pub fn prefill(
        &mut self,
        endpoint: Option<&CustomEndpoint>,
        editing_index: Option<usize>,
        ctx: &mut ViewContext<Self>,
    ) {
        self.editing_index = editing_index;
        self.fetch_models_in_flight = false;
        self.fetch_models_status = None;
        self.scroll_state = Default::default();
        self.endpoint_name_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(endpoint.map(|e| e.name.as_str()).unwrap_or(""), ctx);
        });
        self.endpoint_url_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(endpoint.map(|e| e.url.as_str()).unwrap_or(""), ctx);
        });
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        self.url_has_error = !url.trim().is_empty() && validate_url(&url).is_err();
        self.api_key_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(endpoint.map(|e| e.api_key.as_str()).unwrap_or(""), ctx);
        });
        self.schema_dropdown.update(ctx, |dropdown, ctx| {
            dropdown.set_selected_by_name(
                endpoint
                    .map(|endpoint| endpoint.schema)
                    .unwrap_or_default()
                    .display_name(),
                ctx,
            );
        });
        self.schema = endpoint.map(|endpoint| endpoint.schema).unwrap_or_default();
        // Rebuild model rows
        // Old model row editors will be dropped with the modal body
        self.model_rows.clear();
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        if let Some(ep) = endpoint {
            for model in &ep.models {
                self.model_rows.push(Self::create_model_row(
                    Some(&model.name),
                    model.alias.as_deref(),
                    Some(model.config_key.clone()),
                    font_family,
                    &text_colors,
                    ctx,
                ));
            }
        }
        if self.model_rows.is_empty() {
            self.model_rows.push(Self::create_model_row(
                None,
                None,
                None,
                font_family,
                &text_colors,
                ctx,
            ));
        }
        for row in &self.model_rows {
            let name_editor = row.name_editor.clone();
            ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            let alias_editor = row.alias_editor.clone();
            ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
        }
    }

    pub fn on_open(&mut self, ctx: &mut ViewContext<Self>) {
        self.scroll_state.scroll_to(Pixels::zero());
        self.focus_editor(&self.endpoint_name_editor, ctx);
    }

    pub fn on_close(&mut self, ctx: &mut ViewContext<Self>) {
        self.endpoint_name_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        self.endpoint_url_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        self.api_key_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        for row in &self.model_rows {
            row.name_editor.update(ctx, |editor, ctx| {
                editor.clear_buffer_and_reset_undo_stack(ctx);
            });
            row.alias_editor.update(ctx, |editor, ctx| {
                editor.clear_buffer_and_reset_undo_stack(ctx);
            });
        }
    }

    /// Re-applies theme-derived text colors to every editor in the modal.
    /// Called on appearance changes since editors only snapshot their text
    /// colors at construction.
    fn update_editor_text_colors(&mut self, ctx: &mut ViewContext<Self>) {
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        let mut editors = vec![
            self.endpoint_name_editor.clone(),
            self.endpoint_url_editor.clone(),
            self.api_key_editor.clone(),
        ];
        for row in &self.model_rows {
            editors.push(row.name_editor.clone());
            editors.push(row.alias_editor.clone());
        }
        for editor in editors {
            let colors = text_colors.clone();
            editor.update(ctx, move |editor, ctx| {
                editor.set_text_colors(colors, ctx);
            });
        }
    }

    fn save(&mut self, ctx: &mut ViewContext<Self>) {
        self.validate_url_field(ctx);
        if !self.is_valid(ctx) {
            return;
        }
        let name = self.endpoint_name_editor.as_ref(ctx).buffer_text(ctx);
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        let api_key = self.api_key_editor.as_ref(ctx).buffer_text(ctx);
        let schema = self.selected_schema(ctx);
        let models: Vec<(String, Option<String>, Option<String>)> = self
            .model_rows
            .iter()
            .map(|row| {
                let name = row.name_editor.as_ref(ctx).buffer_text(ctx);
                let alias = row.alias_editor.as_ref(ctx).buffer_text(ctx);
                let alias_opt = if alias.trim().is_empty() {
                    None
                } else {
                    Some(alias)
                };
                (name, alias_opt, row.config_key.clone())
            })
            .filter(|(name, _, _)| !name.trim().is_empty())
            .collect();
        if let Some(index) = self.editing_index {
            ctx.emit(CustomEndpointModalEvent::SaveEndpoint {
                index,
                name,
                url,
                api_key,
                schema,
                models,
            });
        } else {
            ctx.emit(CustomEndpointModalEvent::AddEndpoint {
                name,
                url,
                api_key,
                schema,
                models,
            });
        }
    }

    /// Returns the schema currently selected in the dropdown.
    ///
    /// The schema dropdown renders its popup externally (see
    /// `set_render_popup_externally`), so the selection action does not bubble
    /// through the dropdown to update `self.schema` via `SetSchema`. Read the
    /// dropdown's mirrored selection directly instead, falling back to the
    /// last known schema.
    fn selected_schema(&self, ctx: &AppContext) -> CustomEndpointSchema {
        match self.schema_dropdown.as_ref(ctx).selected_action() {
            Some(CustomEndpointModalAction::SetSchema(schema)) => schema,
            _ => self.schema,
        }
    }

    fn cancel(&mut self, ctx: &mut ViewContext<Self>) {
        ctx.emit(CustomEndpointModalEvent::Close);
    }

    fn apply_preset(&mut self, preset: EndpointPreset, ctx: &mut ViewContext<Self>) {
        let (name, url, schema, preset_models) = preset.defaults();
        self.endpoint_name_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(name, ctx);
        });
        self.endpoint_url_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(url, ctx);
        });
        self.schema = schema;
        self.schema_dropdown.update(ctx, |dropdown, ctx| {
            dropdown.set_selected_by_name(schema.display_name(), ctx);
        });
        self.url_has_error = validate_url(url).is_err();
        self.fetch_models_status = None;
        if !preset_models.is_empty() {
            self.replace_model_rows(preset_models, ctx);
        }
        ctx.notify();
    }

    fn replace_model_rows(&mut self, models: &[(&str, &str)], ctx: &mut ViewContext<Self>) {
        self.model_rows.clear();
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        for (name, alias) in models {
            let alias_opt = (!alias.trim().is_empty()).then_some(*alias);
            let row =
                Self::create_model_row(Some(name), alias_opt, None, font_family, &text_colors, ctx);
            let name_editor = row.name_editor.clone();
            ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            let alias_editor = row.alias_editor.clone();
            ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            self.model_rows.push(row);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn fetch_models(&mut self, ctx: &mut ViewContext<Self>) {
        if self.fetch_models_in_flight {
            return;
        }
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        let Some(models_url) = normalize_models_list_url(&url) else {
            self.fetch_models_status = Some(("Enter a valid endpoint URL first.".to_owned(), true));
            ctx.notify();
            return;
        };
        let api_key = self.api_key_editor.as_ref(ctx).buffer_text(ctx);
        let schema = self.selected_schema(ctx);
        self.fetch_models_in_flight = true;
        self.fetch_models_status = Some((format!("Fetching {models_url}..."), false));
        ctx.notify();
        ctx.spawn(
            async move { fetch_remote_model_ids(models_url, api_key, schema).await },
            |me, result, ctx| {
                me.fetch_models_in_flight = false;
                match result {
                    Ok(model_ids) if model_ids.is_empty() => {
                        me.fetch_models_status =
                            Some(("Endpoint returned no models.".to_owned(), true));
                    }
                    Ok(model_ids) => {
                        let added = me.append_discovered_models(&model_ids, ctx);
                        me.fetch_models_status =
                            Some((format!("Loaded {added} model(s) from /models."), false));
                    }
                    Err(err) => {
                        me.fetch_models_status = Some((err, true));
                    }
                }
                ctx.notify();
            },
        );
    }

    #[cfg(target_family = "wasm")]
    fn fetch_models(&mut self, ctx: &mut ViewContext<Self>) {
        self.fetch_models_status =
            Some(("Model discovery is unavailable on web.".to_owned(), true));
        ctx.notify();
    }

    #[cfg(not(target_family = "wasm"))]
    fn append_discovered_models(
        &mut self,
        model_ids: &[String],
        ctx: &mut ViewContext<Self>,
    ) -> usize {
        const MAX_DISCOVERED_MODELS: usize = 20;
        let mut existing: std::collections::HashSet<String> = self
            .model_rows
            .iter()
            .map(|row| {
                row.name_editor
                    .as_ref(ctx)
                    .buffer_text(ctx)
                    .trim()
                    .to_owned()
            })
            .filter(|name| !name.is_empty())
            .collect();
        let has_single_empty_row = self.model_rows.len() == 1
            && self.model_rows[0]
                .name_editor
                .as_ref(ctx)
                .buffer_text(ctx)
                .trim()
                .is_empty();
        if has_single_empty_row {
            self.model_rows.clear();
        }
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        let mut added = 0;
        for id in model_ids.iter().take(MAX_DISCOVERED_MODELS) {
            let trimmed = id.trim();
            if trimmed.is_empty() || !existing.insert(trimmed.to_owned()) {
                continue;
            }
            let row =
                Self::create_model_row(Some(trimmed), None, None, font_family, &text_colors, ctx);
            let name_editor = row.name_editor.clone();
            ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            let alias_editor = row.alias_editor.clone();
            ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            self.model_rows.push(row);
            added += 1;
        }
        if self.model_rows.is_empty() {
            self.add_model(ctx);
        }
        added
    }

    fn add_model(&mut self, ctx: &mut ViewContext<Self>) {
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        let row = Self::create_model_row(None, None, None, font_family, &text_colors, ctx);
        // Subscribe to the new editors
        let name_editor = row.name_editor.clone();
        ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
            me.handle_model_editor_event(&editor, event, ctx);
        });
        let alias_editor = row.alias_editor.clone();
        ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
            me.handle_model_editor_event(&editor, event, ctx);
        });
        self.model_rows.push(row);
        // ClippedScrollable clamps this to its true maximum after laying out the new row.
        // Until the form overflows, that maximum remains zero and the modal grows naturally.
        self.scroll_state.scroll_to(Pixels::new(f32::MAX));
        ctx.notify();
    }

    fn remove_model(&mut self, index: usize, ctx: &mut ViewContext<Self>) {
        if index < self.model_rows.len() {
            let _row = self.model_rows.remove(index);
            ctx.notify();
        }
    }

    fn is_valid(&self, app: &AppContext) -> bool {
        let name = self.endpoint_name_editor.as_ref(app).buffer_text(app);
        let url = self.endpoint_url_editor.as_ref(app).buffer_text(app);
        let api_key = self.api_key_editor.as_ref(app).buffer_text(app);
        let has_models = self.model_rows.iter().any(|row| {
            !row.name_editor
                .as_ref(app)
                .buffer_text(app)
                .trim()
                .is_empty()
        });
        is_endpoint_form_valid(&name, &url, &api_key, has_models)
    }

    fn focus_editor(&self, editor: &ViewHandle<EditorView>, ctx: &mut ViewContext<Self>) {
        ctx.focus(editor);
        let position_id = if self.endpoint_name_editor == *editor {
            Some(ENDPOINT_NAME_SCROLL_POSITION_ID.to_string())
        } else if self.endpoint_url_editor == *editor {
            Some(ENDPOINT_URL_SCROLL_POSITION_ID.to_string())
        } else if self.api_key_editor == *editor {
            Some(API_KEY_SCROLL_POSITION_ID.to_string())
        } else {
            self.model_rows
                .iter()
                .position(|row| row.name_editor == *editor || row.alias_editor == *editor)
                .map(model_row_scroll_position_id)
        };
        if let Some(position_id) = position_id {
            self.scroll_state.scroll_to_position(ScrollTarget {
                position_id,
                mode: ScrollToPositionMode::FullyIntoView,
            });
            ctx.notify();
        }
    }

    fn focus_next_editor(&self, current: &ViewHandle<EditorView>, ctx: &mut ViewContext<Self>) {
        let mut editors: Vec<&ViewHandle<EditorView>> = vec![
            &self.endpoint_name_editor,
            &self.endpoint_url_editor,
            &self.api_key_editor,
        ];
        for row in &self.model_rows {
            editors.push(&row.name_editor);
            editors.push(&row.alias_editor);
        }
        if let Some(pos) = editors.iter().position(|e| *e == current) {
            let next = (pos + 1) % editors.len();
            self.focus_editor(editors[next], ctx);
        }
    }

    fn focus_prev_editor(&self, current: &ViewHandle<EditorView>, ctx: &mut ViewContext<Self>) {
        let mut editors: Vec<&ViewHandle<EditorView>> = vec![
            &self.endpoint_name_editor,
            &self.endpoint_url_editor,
            &self.api_key_editor,
        ];
        for row in &self.model_rows {
            editors.push(&row.name_editor);
            editors.push(&row.alias_editor);
        }
        if let Some(pos) = editors.iter().position(|e| *e == current) {
            let prev = if pos == 0 { editors.len() - 1 } else { pos - 1 };
            self.focus_editor(editors[prev], ctx);
        }
    }

    fn handle_endpoint_name_event(&mut self, event: &EditorEvent, ctx: &mut ViewContext<Self>) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) => {
                self.focus_editor(&self.endpoint_url_editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_prev_editor(&self.endpoint_name_editor, ctx);
            }
            EditorEvent::Enter => {
                self.focus_editor(&self.endpoint_url_editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                ctx.notify();
            }
            _ => {}
        }
    }

    fn handle_endpoint_url_event(&mut self, event: &EditorEvent, ctx: &mut ViewContext<Self>) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) => {
                self.validate_url_field(ctx);
                self.focus_editor(&self.api_key_editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.validate_url_field(ctx);
                self.focus_editor(&self.endpoint_name_editor, ctx);
            }
            EditorEvent::Enter => {
                self.validate_url_field(ctx);
                self.focus_editor(&self.api_key_editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) if !self.validate_url_field(ctx) => {
                ctx.notify();
            }
            _ => {}
        }
    }

    fn validate_url_field(&mut self, ctx: &mut ViewContext<Self>) -> bool {
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        let had_error = self.url_has_error;
        self.url_has_error = !url.trim().is_empty() && validate_url(&url).is_err();
        let changed = self.url_has_error != had_error;
        if changed {
            ctx.notify();
        }
        changed
    }

    fn handle_api_key_event(&mut self, event: &EditorEvent, ctx: &mut ViewContext<Self>) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) => {
                if let Some(first_row) = self.model_rows.first() {
                    self.focus_editor(&first_row.name_editor, ctx);
                }
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_editor(&self.endpoint_url_editor, ctx);
            }
            EditorEvent::Enter => {
                if let Some(first_row) = self.model_rows.first() {
                    self.focus_editor(&first_row.name_editor, ctx);
                }
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                ctx.notify();
            }
            _ => {}
        }
    }

    fn handle_model_editor_event(
        &mut self,
        editor: &ViewHandle<EditorView>,
        event: &EditorEvent,
        ctx: &mut ViewContext<Self>,
    ) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) | EditorEvent::Enter => {
                self.focus_next_editor(editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_prev_editor(editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                ctx.notify();
            }
            _ => {}
        }
    }
}

impl Entity for CustomEndpointModal {
    type Event = CustomEndpointModalEvent;
}

impl View for CustomEndpointModal {
    fn ui_name() -> &'static str {
        "CustomEndpointModal"
    }

    fn render(&self, app: &AppContext) -> Box<dyn Element> {
        let appearance = Appearance::as_ref(app);
        let theme = appearance.theme();

        let is_valid = self.is_valid(app);
        let is_editing = self.editing_index.is_some();

        let label_font_family = appearance.ui_font_family();
        let label_text_color = theme.active_ui_text_color().into();
        let label = move |text: &'static str| {
            Text::new(text, label_font_family, LABEL_FONT_SIZE)
                .with_color(label_text_color)
                .finish()
        };

        let input_style = UiComponentStyles {
            width: Some(INPUT_WIDTH),
            ..Default::default()
        };
        let button_style = UiComponentStyles {
            font_size: Some(14.),
            padding: Some(Coords::uniform(8.).left(12.).right(12.)),
            ..Default::default()
        };

        let mut column = Flex::column();

        // Description
        column.add_child(
            Container::new(
                Text::new(
                    "Provide your endpoint details below. You can add as many models from the endpoint as you'd like and can also provide aliases for the model picker in your input.",
                    appearance.ui_font_family(),
                    LABEL_FONT_SIZE,
                )
                .with_color(theme.nonactive_ui_text_color().into())
                .soft_wrap(true)
                .finish(),
            )
            .with_margin_bottom(16.)
            .finish(),
        );
        if ChannelState::is_local_only() && !is_editing {
            column.add_child(
                Container::new(label("Quick presets"))
                    .with_margin_bottom(6.)
                    .finish(),
            );
            let mut presets_row = Flex::row().with_spacing(8.);
            for (preset, mouse_state) in EndpointPreset::ALL
                .into_iter()
                .zip(self.preset_button_mouse_states.iter())
            {
                let btn = appearance
                    .ui_builder()
                    .button(ButtonVariant::Secondary, mouse_state.clone())
                    .with_text_label(preset.label().to_owned())
                    .with_style(UiComponentStyles {
                        font_size: Some(12.),
                        padding: Some(Coords::uniform(4.).left(8.).right(8.)),
                        ..Default::default()
                    })
                    .build()
                    .on_click(move |ctx, _, _| {
                        ctx.dispatch_typed_action(CustomEndpointModalAction::ApplyPreset(preset));
                    })
                    .finish();
                presets_row.add_child(btn);
            }
            column.add_child(
                Container::new(presets_row.finish())
                    .with_margin_bottom(16.)
                    .finish(),
            );
        }
        // Request/response protocol
        column.add_child(
            Container::new(label("API schema"))
                .with_margin_bottom(4.)
                .finish(),
        );
        column.add_child(
            Container::new(ChildView::new(&self.schema_dropdown).finish())
                .with_margin_bottom(16.)
                .finish(),
        );

        // Endpoint name
        column.add_child(
            Container::new(label("Endpoint name"))
                .with_margin_bottom(4.)
                .finish(),
        );
        column.add_child(
            SavePosition::new(
                Container::new(
                    appearance
                        .ui_builder()
                        .text_input(self.endpoint_name_editor.clone())
                        .with_style(input_style)
                        .build()
                        .finish(),
                )
                .with_margin_bottom(16.)
                .finish(),
                ENDPOINT_NAME_SCROLL_POSITION_ID,
            )
            .finish(),
        );

        // Endpoint URL
        column.add_child(
            Container::new(label("Endpoint URL"))
                .with_margin_bottom(4.)
                .finish(),
        );
        let url_border_fill = if self.url_has_error {
            theme.ui_error_color().into()
        } else {
            theme.outline()
        };
        column.add_child(
            SavePosition::new(
                Container::new(
                    appearance
                        .ui_builder()
                        .text_input(self.endpoint_url_editor.clone())
                        .with_style(input_style)
                        .build()
                        .finish(),
                )
                .with_border(Border::all(1.).with_border_fill(url_border_fill))
                .with_corner_radius(CornerRadius::with_all(Radius::Pixels(4.)))
                .with_margin_bottom(16.)
                .finish(),
                ENDPOINT_URL_SCROLL_POSITION_ID,
            )
            .finish(),
        );

        // API key
        column.add_child(
            Container::new(label(if ChannelState::is_local_only() {
                "API key (optional for local gateways)"
            } else {
                "API key"
            }))
            .with_margin_bottom(4.)
            .finish(),
        );
        column.add_child(
            SavePosition::new(
                Container::new(
                    appearance
                        .ui_builder()
                        .text_input(self.api_key_editor.clone())
                        .with_style(input_style)
                        .build()
                        .finish(),
                )
                .with_margin_bottom(16.)
                .finish(),
                API_KEY_SCROLL_POSITION_ID,
            )
            .finish(),
        );

        // Model rows
        let has_remove_model_button = self.model_rows.len() > 1;
        let mut model_labels = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_spacing(REMOVE_MODEL_BUTTON_SPACING)
            .with_child(
                Flex::row()
                    .with_spacing(MODEL_ROW_SPACING)
                    .with_child(
                        ConstrainedBox::new(label("Model name"))
                            .with_width(MODEL_INPUT_WIDTH)
                            .finish(),
                    )
                    .with_child(
                        ConstrainedBox::new(label("Model alias (optional)"))
                            .with_width(MODEL_INPUT_WIDTH)
                            .finish(),
                    )
                    .finish(),
            );
        if has_remove_model_button {
            model_labels.add_child(
                ConstrainedBox::new(Empty::new().finish())
                    .with_width(REMOVE_MODEL_BUTTON_COL_WIDTH)
                    .finish(),
            );
        }

        // Model column labels
        column.add_child(
            Container::new(model_labels.finish())
                .with_margin_bottom(4.)
                .finish(),
        );

        for (i, row) in self.model_rows.iter().enumerate() {
            let name_input = appearance
                .ui_builder()
                .text_input(row.name_editor.clone())
                .with_style(UiComponentStyles {
                    width: Some(MODEL_INPUT_WIDTH),
                    ..Default::default()
                })
                .build()
                .finish();

            let alias_input = appearance
                .ui_builder()
                .text_input(row.alias_editor.clone())
                .with_style(UiComponentStyles {
                    width: Some(MODEL_INPUT_WIDTH),
                    ..Default::default()
                })
                .build()
                .finish();

            let remove_button = if self.model_rows.len() > 1 {
                appearance
                    .ui_builder()
                    .close_button(20., row.remove_mouse_state.clone())
                    .build()
                    .on_click(move |ctx, _, _| {
                        ctx.dispatch_typed_action(CustomEndpointModalAction::RemoveModel(i));
                    })
                    .finish()
            } else {
                Empty::new().finish()
            };
            let model_inputs = Flex::row()
                .with_spacing(MODEL_ROW_SPACING)
                .with_child(name_input)
                .with_child(alias_input)
                .finish();

            let mut row = Flex::row()
                .with_main_axis_size(MainAxisSize::Max)
                .with_cross_axis_alignment(CrossAxisAlignment::Center)
                .with_spacing(REMOVE_MODEL_BUTTON_SPACING)
                .with_child(model_inputs);
            if has_remove_model_button {
                row.add_child(
                    ConstrainedBox::new(remove_button)
                        .with_width(REMOVE_MODEL_BUTTON_COL_WIDTH)
                        .finish(),
                );
            }
            let row = row.finish();

            column.add_child(
                SavePosition::new(
                    Container::new(row).with_margin_bottom(12.).finish(),
                    &model_row_scroll_position_id(i),
                )
                .finish(),
            );
        }

        let add_model_button = appearance
            .ui_builder()
            .button(
                ButtonVariant::Secondary,
                self.add_model_button_mouse_state.clone(),
            )
            .with_text_label("+ Add model".to_string())
            .with_style(UiComponentStyles {
                font_size: Some(14.),
                padding: Some(Coords::uniform(6.).left(8.).right(8.)),
                ..Default::default()
            })
            .build()
            .on_click(move |ctx, _, _| {
                ctx.dispatch_typed_action(CustomEndpointModalAction::AddModel);
            })
            .finish();

        let mut model_actions = Flex::row()
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_spacing(8.)
            .with_child(add_model_button);
        #[cfg(not(target_family = "wasm"))]
        if ChannelState::is_local_only() {
            let mut fetch_button = appearance
                .ui_builder()
                .button(
                    ButtonVariant::Secondary,
                    self.fetch_models_button_mouse_state.clone(),
                )
                .with_text_label(if self.fetch_models_in_flight {
                    "Fetching...".to_owned()
                } else {
                    "Fetch models".to_owned()
                })
                .with_style(UiComponentStyles {
                    font_size: Some(14.),
                    padding: Some(Coords::uniform(6.).left(8.).right(8.)),
                    ..Default::default()
                });
            if self.fetch_models_in_flight {
                fetch_button = fetch_button.disabled();
            }
            model_actions.add_child(
                fetch_button
                    .build()
                    .on_click(|ctx, _, _| {
                        ctx.dispatch_typed_action(CustomEndpointModalAction::FetchModels);
                    })
                    .finish(),
            );
        }
        column.add_child(
            Container::new(model_actions.finish())
                .with_margin_bottom(if self.fetch_models_status.is_some() {
                    8.
                } else {
                    24.
                })
                .finish(),
        );
        if let Some((status, is_error)) = &self.fetch_models_status {
            column.add_child(
                Container::new(
                    Text::new(status.clone(), appearance.ui_font_family(), LABEL_FONT_SIZE)
                        .with_color(if *is_error {
                            theme.ui_error_color()
                        } else {
                            theme.nonactive_ui_text_color().into()
                        })
                        .soft_wrap(true)
                        .finish(),
                )
                .with_margin_bottom(16.)
                .finish(),
            );
        }

        // Bottom buttons row
        let mut buttons_row = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Center);

        // Remove button (only when editing)
        if is_editing {
            buttons_row.add_child(ChildView::new(&self.remove_endpoint_button).finish());
        }

        buttons_row.add_child(Expanded::new(1., Empty::new().finish()).finish());

        buttons_row.add_child(
            appearance
                .ui_builder()
                .button(
                    ButtonVariant::Secondary,
                    self.cancel_button_mouse_state.clone(),
                )
                .with_text_label("Cancel".to_string())
                .with_style(button_style)
                .build()
                .on_click(move |ctx, _, _| {
                    ctx.dispatch_typed_action(CustomEndpointModalAction::Cancel);
                })
                .finish(),
        );

        let mut save_button = appearance
            .ui_builder()
            .button(ButtonVariant::Accent, self.save_button_mouse_state.clone())
            .with_text_label(if is_editing {
                "Save".to_string()
            } else {
                "Add endpoint".to_string()
            })
            .with_style(button_style);
        if !is_valid {
            save_button = save_button.disabled();
        }

        buttons_row.add_child(
            Container::new(
                save_button
                    .build()
                    .on_click(move |ctx, _, _| {
                        ctx.dispatch_typed_action(CustomEndpointModalAction::Save);
                    })
                    .finish(),
            )
            .with_margin_left(12.)
            .finish(),
        );

        let scrollable_content = ClippedScrollable::vertical(
            self.scroll_state.clone(),
            Container::new(column.finish())
                .with_margin_right(SCROLL_CONTENT_RIGHT_MARGIN)
                .finish(),
            ScrollbarWidth::Custom(MODAL_SCROLLBAR_WIDTH),
            theme.nonactive_ui_text_color().into(),
            theme.active_ui_text_color().into(),
            warpui::elements::Fill::None,
        )
        .with_overlayed_scrollbar()
        .with_padding_start(0.)
        .with_padding_end(0.)
        .finish();
        let buttons_row = SavePosition::new(
            Container::new(buttons_row.finish())
                .with_margin_right(SCROLL_CONTENT_RIGHT_MARGIN)
                .finish(),
            ACTIONS_POSITION_ID,
        )
        .for_single_frame()
        .finish();

        // Render the schema dropdown popup at the outermost Stack level so it
        // paints after all form content and appears on top of sibling fields.
        let schema_popup = self.schema_dropdown.as_ref(app).render_menu_as_overlay();
        let mut outer_stack = Stack::new();
        outer_stack.add_child(
            Flex::column()
                .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
                .with_child(Shrinkable::new(1., scrollable_content).finish())
                .with_child(buttons_row)
                .finish(),
        );
        if let Some((popup, positioning)) = schema_popup {
            outer_stack.add_positioned_overlay_child(popup, positioning);
        }
        outer_stack.finish()
    }
}

fn validate_url(url: &str) -> Result<(), &'static str> {
    if url.trim().is_empty() {
        return Ok(());
    }
    validate_custom_endpoint_url(url)
}

fn is_endpoint_form_valid(name: &str, url: &str, api_key: &str, has_models: bool) -> bool {
    let api_key_ok = ChannelState::is_local_only() || !api_key.trim().is_empty();
    !name.trim().is_empty()
        && !url.trim().is_empty()
        && api_key_ok
        && has_models
        && validate_url(url).is_ok()
}

#[cfg(not(target_family = "wasm"))]
async fn fetch_remote_model_ids(
    models_url: String,
    api_key: String,
    schema: CustomEndpointSchema,
) -> Result<Vec<String>, String> {
    async_compat::Compat::new(async move {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|err| format!("Failed to build HTTP client: {err}"))?;
        let mut request = client.get(&models_url);
        let trimmed_key = api_key.trim();
        if !trimmed_key.is_empty() {
            match schema {
                CustomEndpointSchema::AnthropicMessages => {
                    request = request
                        .header("x-api-key", trimmed_key)
                        .header("anthropic-version", "2023-06-01");
                }
                CustomEndpointSchema::OpenaiChatCompletions
                | CustomEndpointSchema::OpenaiResponses => {
                    request = request.bearer_auth(trimmed_key);
                }
            }
        }
        let response = request
            .send()
            .await
            .map_err(|err| format!("Failed to reach {models_url}: {err}"))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|err| format!("Failed to read response body: {err}"))?;
        if !status.is_success() {
            return Err(format!("HTTP {status} from {models_url}"));
        }
        let payload: serde_json::Value = serde_json::from_str(&body)
            .map_err(|err| format!("Invalid JSON from /models: {err}"))?;
        let ids = payload
            .get("data")
            .and_then(serde_json::Value::as_array)
            .or_else(|| payload.get("models").and_then(serde_json::Value::as_array))
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        item.get("id")
                            .or_else(|| item.get("name"))
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(ids)
    })
    .await
}

impl TypedActionView for CustomEndpointModal {
    type Action = CustomEndpointModalAction;

    fn handle_action(&mut self, action: &Self::Action, ctx: &mut ViewContext<Self>) {
        match action {
            CustomEndpointModalAction::Cancel => self.cancel(ctx),
            CustomEndpointModalAction::Save => self.save(ctx),
            CustomEndpointModalAction::AddModel => self.add_model(ctx),
            CustomEndpointModalAction::RemoveModel(index) => self.remove_model(*index, ctx),
            CustomEndpointModalAction::RemoveEndpoint => {
                if let Some(index) = self.editing_index {
                    ctx.emit(CustomEndpointModalEvent::RemoveEndpoint { index });
                }
            }
            CustomEndpointModalAction::SetSchema(schema) => {
                self.schema = *schema;
                ctx.notify();
            }
            CustomEndpointModalAction::ApplyPreset(preset) => self.apply_preset(*preset, ctx),
            CustomEndpointModalAction::FetchModels => self.fetch_models(ctx),
        }
    }
}

#[cfg(test)]
#[path = "custom_inference_modal_tests.rs"]
mod tests;

pub struct CustomEndpointModalViewState {
    state: ModalViewState<Modal<CustomEndpointModal>>,
}

impl CustomEndpointModalViewState {
    pub fn new(state: ModalViewState<Modal<CustomEndpointModal>>) -> Self {
        Self { state }
    }

    pub fn is_open(&self) -> bool {
        self.state.is_open()
    }

    pub fn render(&self) -> Box<dyn Element> {
        self.state.render()
    }

    pub fn set_title<T: View>(&mut self, title: Option<String>, ctx: &mut ViewContext<T>) {
        self.state.view.update(ctx, |modal, ctx| {
            modal.set_title(title);
            ctx.notify();
        });
    }

    pub fn prefill<T: View>(
        &mut self,
        endpoint: Option<&CustomEndpoint>,
        editing_index: Option<usize>,
        ctx: &mut ViewContext<T>,
    ) {
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.prefill(endpoint, editing_index, ctx);
            });
        });
    }

    pub fn open<T: View>(&mut self, ctx: &mut ViewContext<T>) {
        self.state.open();
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.on_open(ctx);
            });
        });
    }

    pub fn close<T: View>(&mut self, ctx: &mut ViewContext<T>) {
        self.state.close();
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.on_close(ctx);
            });
        });
    }
}
