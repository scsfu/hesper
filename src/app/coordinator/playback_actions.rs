use super::*;

impl BackendCoordinator {
    pub(super) async fn check_hotplug(&mut self) {
        self.save_session_now |= self.last_session_save.elapsed() >= Duration::from_secs(5);
        let current_topo = self.engine.topology_version();
        if current_topo != self.last_seen_topology {
            self.last_seen_topology = current_topo;
            let eng = Arc::clone(&self.engine);
            if let Ok((maybe_sink, hdmi_supported)) = tokio::task::spawn_blocking(move || {
                (
                    eng.query_active_sink_name(),
                    eng.query_sink_supports_iec958_eac3(),
                )
            })
            .await
            {
                if hdmi_supported != self.active_hdmi_supported {
                    self.active_hdmi_supported = hdmi_supported;
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::HdmiPassthroughSupported(hdmi_supported))
                        .await;
                }
                if self.active_ctrl.is_none()
                    && let Some(new_sink) = maybe_sink
                    && new_sink != self.active_sink_name
                {
                    let prev = self.active_sink_name.clone();
                    self.engine.snapshot_sender().send_modify(|s| {
                        s.active_sink_name = new_sink.clone();
                    });
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Status(format!(
                            "Audio output changed ({prev} -> {new_sink})"
                        )))
                        .await;
                }
            }
        }
    }

    pub(super) async fn playback_event(
        &mut self,
        ev: Result<PlaybackEvent, tokio::sync::broadcast::error::RecvError>,
    ) {
        if matches!(
            ev,
            Ok(PlaybackEvent::TrackChanged(_) | PlaybackEvent::Seeked { .. })
        ) {
            self.save_session_now = true;
        }
        if let Ok(PlaybackEvent::AudioDeviceChanged {
            previous_sink,
            current_sink,
            reconnected,
        }) = ev
            && reconnected
        {
            let label = if current_sink.is_empty() {
                "default sink".to_string()
            } else {
                current_sink.clone()
            };
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(format!(
                    "Audio device switched ({previous_sink} -> {label}); clock re-verified"
                )))
                .await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Status(format!("Audio output active: {label}")))
                .await;
            let eng = Arc::clone(&self.engine);
            if let Ok(hdmi_supported) =
                tokio::task::spawn_blocking(move || eng.query_sink_supports_iec958_eac3()).await
                && hdmi_supported != self.active_hdmi_supported
            {
                self.active_hdmi_supported = hdmi_supported;
                let _ = self
                    .ui_tx
                    .send(UiUpdate::HdmiPassthroughSupported(hdmi_supported))
                    .await;
            }
        }
    }

    pub(super) async fn snapshot_changed(
        &mut self,
        changed: Result<(), tokio::sync::watch::error::RecvError>,
    ) {
        if changed.is_ok() {
            let snap = self.snap_watch.borrow_and_update().clone();
            self.save_session_now |= matches!(snap.state, PlaybackState::Paused);
            let sink_changed =
                !snap.active_sink_name.is_empty() && snap.active_sink_name != self.active_sink_name;
            let mode_changed = snap.route_mode != self.active_route_mode;
            if sink_changed {
                self.active_sink_name = snap.active_sink_name.clone();
            }
            if mode_changed {
                self.active_route_mode = snap.route_mode;
            }
            if sink_changed || mode_changed {
                let state = OffsetState::for_device(
                    &self.active_sink_name,
                    self.active_route_mode,
                    &self.config.lyrics_offsets,
                );
                let _ = self.ui_tx.send(UiUpdate::DeviceOffset(state)).await;
            }
        }
    }

    pub(super) async fn playback_command(&mut self, cmd: PlaybackCommand) -> LoopStep {
        match cmd {
            PlaybackCommand::Pause => {
                if let Some(ctrl) = self.active_ctrl.as_ref() {
                    ctrl.set_paused(true);
                    let _ = self.engine.set_paused(true);
                }
                self.save_session_now = true;
            }
            PlaybackCommand::Resume => {
                if let Some(ctrl) = self.active_ctrl.as_ref() {
                    ctrl.set_paused(false);
                    let _ = self.engine.set_paused(false);
                } else if let Some(track) = self.queue_engine.current_track().cloned() {
                    #[cfg(feature = "online")]
                    {
                        let seek_ms = paused_resume_position(&self.engine, &track);
                        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
                        self.active_session_id = self.active_session_id.wrapping_add(1);
                        start_track_session(
                            self.active_session_id,
                            track,
                            seek_ms,
                            false,
                            false,
                            self.strict,
                            self.volume,
                            Arc::clone(&self.engine),
                            &mut self.active_ctrl,
                            &mut self.current_online_plan,
                            &mut self.prefetch_task,
                            &self.storefront,
                            self.amp_client.as_ref(),
                            self.http_client.as_ref(),
                            &self.config.wrapper_url,
                            &mut self.wrapper_client,
                            self.prefetch_coord.as_ref(),
                            &mut self.wrapper_state,
                            &self.queue_engine,
                            self.cache_store.as_ref(),
                            &self.ui_tx,
                            &self.mpris_upd_tx,
                            &self.worker_done_tx,
                        )
                        .await;
                    }
                    #[cfg(not(feature = "online"))]
                    {
                        let _ = track;
                        let _ = self
                            .ui_tx
                            .send(UiUpdate::Toast(
                                "当前构建未启用 online feature，仅支持无头 play-local".to_string(),
                            ))
                            .await;
                    }
                }
            }
            PlaybackCommand::SeekMs(_)
                if self
                    .engine
                    .controller()
                    .snapshot()
                    .current_track
                    .as_ref()
                    .is_some_and(am_core::TrackMetadata::is_live) => {}
            PlaybackCommand::SeekMs(ms) => {
                #[cfg(feature = "online")]
                let handled_online_seek = if self.active_ctrl.is_some()
                    && let Some(track) = self.queue_engine.current_track().cloned()
                    && self
                        .current_online_plan
                        .as_ref()
                        .is_some_and(|(id, _)| id == &track.id)
                {
                    self.active_session_id = self.active_session_id.wrapping_add(1);
                    start_track_session(
                        self.active_session_id,
                        track,
                        ms,
                        false,
                        true,
                        self.strict,
                        self.volume,
                        Arc::clone(&self.engine),
                        &mut self.active_ctrl,
                        &mut self.current_online_plan,
                        &mut self.prefetch_task,
                        &self.storefront,
                        self.amp_client.as_ref(),
                        self.http_client.as_ref(),
                        &self.config.wrapper_url,
                        &mut self.wrapper_client,
                        self.prefetch_coord.as_ref(),
                        &mut self.wrapper_state,
                        &self.queue_engine,
                        self.cache_store.as_ref(),
                        &self.ui_tx,
                        &self.mpris_upd_tx,
                        &self.worker_done_tx,
                    )
                    .await;
                    true
                } else {
                    false
                };
                #[cfg(not(feature = "online"))]
                let handled_online_seek = false;

                if !handled_online_seek && let Some(ctrl) = self.active_ctrl.as_ref() {
                    ctrl.request_seek_ms(ms);
                } else if !handled_online_seek
                    && let Some(track) = self.queue_engine.current_track()
                    && self.engine.controller().snapshot().state == PlaybackState::Paused
                {
                    let seek_ms = seekable_position(ms, track.duration_ms);
                    self.engine.reset_clock_for_track_transition(seek_ms);
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::TrackSelected {
                            session_id: self.active_session_id,
                            track_id: track.id.clone(),
                            duration_ms: track.duration_ms,
                            seek_ms,
                            reuse_visuals: true,
                        })
                        .await;
                    let _ = self.engine.event_sender().send(PlaybackEvent::Seeked {
                        position_ms: seek_ms,
                    });
                    self.save_session_now = true;
                }
            }
            PlaybackCommand::SetVolume(v) => {
                let clamped = v.clamp(0.0, 1.0);
                self.volume = if self.strict { 1.0 } else { clamped };
                self.config.volume = self.volume;
                persist_config_async(&self.config, &self.config_path);
                if let Some(ctrl) = self.active_ctrl.as_ref() {
                    ctrl.set_volume(self.volume);
                } else {
                    let _ = self.engine.set_volume(self.volume);
                    self.engine
                        .snapshot_sender()
                        .send_modify(|s| s.volume = self.volume);
                }
            }
            PlaybackCommand::SetStrictBitPerfect(next_strict) => {
                self.strict = next_strict;
                self.config.strict_bit_perfect = self.strict;
                if self.strict {
                    self.volume = 1.0;
                    self.config.volume = 1.0;
                }
                persist_config_async(&self.config, &self.config_path);
                if let Some(ctrl) = self.active_ctrl.as_ref() {
                    if self.strict {
                        ctrl.set_volume(1.0);
                    }
                    ctrl.set_strict(self.strict);
                } else {
                    if self.strict {
                        let _ = self.engine.set_volume(1.0);
                    }
                    self.engine.snapshot_sender().send_modify(|s| {
                        s.strict_bit_perfect = self.strict;
                        s.route_mode = if self.strict {
                            OutputRouteMode::PcmBitPerfect
                        } else {
                            OutputRouteMode::PcmStandard
                        };
                        if self.strict {
                            s.volume = 1.0;
                        }
                    });
                }
            }
            PlaybackCommand::Next => match self.queue_engine.step_next() {
                QueueAdvance::PlayIndex(next_idx) => {
                    if let Some(track) = self.queue_engine.queue().get(next_idx).cloned() {
                        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
                        #[cfg(feature = "online")]
                        {
                            self.active_session_id = self.active_session_id.wrapping_add(1);
                            start_track_session(
                                self.active_session_id,
                                track.clone(),
                                0,
                                false,
                                false,
                                self.strict,
                                self.volume,
                                Arc::clone(&self.engine),
                                &mut self.active_ctrl,
                                &mut self.current_online_plan,
                                &mut self.prefetch_task,
                                &self.storefront,
                                self.amp_client.as_ref(),
                                self.http_client.as_ref(),
                                &self.config.wrapper_url,
                                &mut self.wrapper_client,
                                self.prefetch_coord.as_ref(),
                                &mut self.wrapper_state,
                                &self.queue_engine,
                                self.cache_store.as_ref(),
                                &self.ui_tx,
                                &self.mpris_upd_tx,
                                &self.worker_done_tx,
                            )
                            .await;
                            if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
                                maybe_spawn_station_continuation(
                                    &self.queue_engine,
                                    &mut self.station_cont_in_flight,
                                    false,
                                    &mut self.station_cont_play_when_ready,
                                    &mut self.station_last_empty_id,
                                    self.amp_client.as_ref(),
                                    self.library_signed_in,
                                    &self.station_next_tx,
                                );
                            } else {
                                maybe_spawn_autoplay_prefill(
                                    &self.queue_engine,
                                    &mut self.autoplay_in_flight,
                                    false,
                                    &mut self.autoplay_play_when_ready,
                                    &mut self.last_autoplay_empty_seed,
                                    self.amp_client.as_ref(),
                                    &self.storefront,
                                    Some(&track),
                                    &self.autoplay_tx,
                                );
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = track;
                    }
                }
                QueueAdvance::NeedAutoplay { seed_track_id } => {
                    #[cfg(feature = "online")]
                    {
                        if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
                            if maybe_spawn_station_continuation(
                                &self.queue_engine,
                                &mut self.station_cont_in_flight,
                                true,
                                &mut self.station_cont_play_when_ready,
                                &mut self.station_last_empty_id,
                                self.amp_client.as_ref(),
                                self.library_signed_in,
                                &self.station_next_tx,
                            ) || self.station_cont_in_flight
                            {
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::Status(
                                        "Radio station fetching next tracks…".to_string(),
                                    ))
                                    .await;
                            } else {
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::Status(
                                        "Reached end of station queue".to_string(),
                                    ))
                                    .await;
                            }
                        } else {
                            let seed_track = seed_track_id
                                .as_deref()
                                .and_then(|id| self.search_song_cache.get(id))
                                .or_else(|| self.queue_engine.current_track())
                                .or_else(|| self.queue_engine.history().first());
                            if !maybe_spawn_autoplay_prefill(
                                &self.queue_engine,
                                &mut self.autoplay_in_flight,
                                true,
                                &mut self.autoplay_play_when_ready,
                                &mut self.last_autoplay_empty_seed,
                                self.amp_client.as_ref(),
                                &self.storefront,
                                seed_track,
                                &self.autoplay_tx,
                            ) && !self.autoplay_in_flight
                            {
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::Status("Reached end of queue".to_string()))
                                    .await;
                            } else {
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::Status(
                                        "∞ Autoplay fetching related tracks…".to_string(),
                                    ))
                                    .await;
                            }
                        }
                    }
                    #[cfg(not(feature = "online"))]
                    let _ = seed_track_id;
                }
                QueueAdvance::Stop => {
                    #[cfg(feature = "online")]
                    {
                        if matches!(self.queue_engine.source(), QueueSource::Station { .. })
                            && (maybe_spawn_station_continuation(
                                &self.queue_engine,
                                &mut self.station_cont_in_flight,
                                true,
                                &mut self.station_cont_play_when_ready,
                                &mut self.station_last_empty_id,
                                self.amp_client.as_ref(),
                                self.library_signed_in,
                                &self.station_next_tx,
                            ) || self.station_cont_in_flight)
                        {
                            let _ = self
                                .ui_tx
                                .send(UiUpdate::Status(
                                    "Radio station fetching next tracks…".to_string(),
                                ))
                                .await;
                            return LoopStep::SelectAgain;
                        }
                    }
                    if let Some(ctrl) = self.active_ctrl.take() {
                        ctrl.request_cancel();
                    }
                    let eng = Arc::clone(&self.engine);
                    let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                    push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false).await;
                    let _ = self
                        .ui_tx
                        .send(UiUpdate::Status("Reached end of queue".to_string()))
                        .await;
                }
            },
            PlaybackCommand::Previous => match self.queue_engine.step_previous() {
                QueueAdvance::PlayIndex(prev_idx) => {
                    if let Some(track) = self.queue_engine.queue().get(prev_idx).cloned() {
                        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
                        #[cfg(feature = "online")]
                        {
                            self.active_session_id = self.active_session_id.wrapping_add(1);
                            start_track_session(
                                self.active_session_id,
                                track,
                                0,
                                false,
                                false,
                                self.strict,
                                self.volume,
                                Arc::clone(&self.engine),
                                &mut self.active_ctrl,
                                &mut self.current_online_plan,
                                &mut self.prefetch_task,
                                &self.storefront,
                                self.amp_client.as_ref(),
                                self.http_client.as_ref(),
                                &self.config.wrapper_url,
                                &mut self.wrapper_client,
                                self.prefetch_coord.as_ref(),
                                &mut self.wrapper_state,
                                &self.queue_engine,
                                self.cache_store.as_ref(),
                                &self.ui_tx,
                                &self.mpris_upd_tx,
                                &self.worker_done_tx,
                            )
                            .await;
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = track;
                    }
                }
                QueueAdvance::NeedAutoplay { .. } | QueueAdvance::Stop => {}
            },
            PlaybackCommand::Stop => {
                self.active_session_id = self.active_session_id.wrapping_add(1);
                #[cfg(feature = "online")]
                if let Some(h) = self.prefetch_task.take() {
                    h.abort();
                }
                if let Some(ctrl) = self.active_ctrl.take() {
                    ctrl.request_cancel();
                }
                let _ = self.ui_tx.send(UiUpdate::TrackQualityState(None)).await;
                let eng = Arc::clone(&self.engine);
                let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
            }
            PlaybackCommand::PlayLocalFiles { paths } => {
                if let Some(first_path) = paths.into_iter().next() {
                    self.active_session_id = self.active_session_id.wrapping_add(1);
                    let _ = self.ui_tx.send(UiUpdate::TrackQualityState(None)).await;
                    if let Some(ctrl) = self.active_ctrl.take() {
                        ctrl.request_cancel();
                    }
                    let ctrl = Arc::new(InteractiveTrackControl::new(self.strict, self.volume));
                    self.active_ctrl = Some(Arc::clone(&ctrl));
                    let title = first_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Local File")
                        .to_string();
                    let source = DecoderTrackSource {
                        track_id: format!("local-{}", self.active_session_id),
                        title,
                        artist: "Local Lossless".to_string(),
                        album: String::new(),
                        start_pts_ms: 0,
                        post_open_seek_ms: None,
                        open_decoder: Box::new(move |tok| {
                            let dec = FfmpegDecoder::open_file(&first_path, tok)
                                .map_err(|e| PlaybackError::AudioFailure(e.to_string()))?;
                            Ok(Box::new(dec) as Box<dyn AudioDecoder>)
                        }),
                    };
                    spawn_interactive_worker(
                        self.active_session_id,
                        Arc::clone(&self.engine),
                        source,
                        ctrl,
                        true,
                        None,
                        self.worker_done_tx.clone(),
                    );
                }
            }
        }
        LoopStep::FinishIteration
    }

    pub(super) async fn sleep_timer_fired(&mut self) {
        self.sleep_timer_task = None;
        self.sleep_after_current_track = false;
        let _ = self
            .ui_tx
            .send(UiUpdate::SleepTimerStatus { label: None })
            .await;
        if let Some(ctrl) = self.active_ctrl.as_ref() {
            ctrl.set_paused(true);
            let _ = self.engine.set_paused(true);
        }
        let _ = self
            .ui_tx
            .send(UiUpdate::Toast("睡眠定时已到，已暂停播放".to_string()))
            .await;
    }

    pub(super) async fn playback_worker_outcome(
        &mut self,
        outcome: PlaybackWorkerOutcome,
    ) -> LoopStep {
        match outcome {
            PlaybackWorkerOutcome::Started(track) => {
                self.queue_engine.record_history(track);
                self.save_session_now = true;
                push_playback_history(&self.ui_tx, &self.queue_engine).await;
            }
            PlaybackWorkerOutcome::Finished { session_id, result } => {
                if session_id != self.active_session_id {
                    return LoopStep::SelectAgain;
                }
                self.active_ctrl = None;
                match result {
                    Ok(TrackEndReason::Completed) => {
                        if self.sleep_after_current_track {
                            self.sleep_after_current_track = false;
                            let _ = self
                                .ui_tx
                                .send(UiUpdate::SleepTimerStatus { label: None })
                                .await;
                            let eng = Arc::clone(&self.engine);
                            let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false)
                                .await;
                            let _ = self
                                .ui_tx
                                .send(UiUpdate::Toast(
                                    "睡眠定时：当前曲目已播完并停止".to_string(),
                                ))
                                .await;
                            return LoopStep::SelectAgain;
                        }
                        match self.queue_engine.advance_on_complete() {
                            QueueAdvance::PlayIndex(next_idx) => {
                                if let Some(track) =
                                    self.queue_engine.queue().get(next_idx).cloned()
                                {
                                    push_queue(
                                        &self.ui_tx,
                                        &self.mpris_upd_tx,
                                        &self.queue_engine,
                                        true,
                                    )
                                    .await;
                                    #[cfg(feature = "online")]
                                    {
                                        self.active_session_id =
                                            self.active_session_id.wrapping_add(1);
                                        start_track_session(
                                            self.active_session_id,
                                            track.clone(),
                                            0,
                                            true,
                                            false,
                                            self.strict,
                                            self.volume,
                                            Arc::clone(&self.engine),
                                            &mut self.active_ctrl,
                                            &mut self.current_online_plan,
                                            &mut self.prefetch_task,
                                            &self.storefront,
                                            self.amp_client.as_ref(),
                                            self.http_client.as_ref(),
                                            &self.config.wrapper_url,
                                            &mut self.wrapper_client,
                                            self.prefetch_coord.as_ref(),
                                            &mut self.wrapper_state,
                                            &self.queue_engine,
                                            self.cache_store.as_ref(),
                                            &self.ui_tx,
                                            &self.mpris_upd_tx,
                                            &self.worker_done_tx,
                                        )
                                        .await;
                                        if matches!(
                                            self.queue_engine.source(),
                                            QueueSource::Station { .. }
                                        ) {
                                            maybe_spawn_station_continuation(
                                                &self.queue_engine,
                                                &mut self.station_cont_in_flight,
                                                false,
                                                &mut self.station_cont_play_when_ready,
                                                &mut self.station_last_empty_id,
                                                self.amp_client.as_ref(),
                                                self.library_signed_in,
                                                &self.station_next_tx,
                                            );
                                        } else {
                                            maybe_spawn_autoplay_prefill(
                                                &self.queue_engine,
                                                &mut self.autoplay_in_flight,
                                                false,
                                                &mut self.autoplay_play_when_ready,
                                                &mut self.last_autoplay_empty_seed,
                                                self.amp_client.as_ref(),
                                                &self.storefront,
                                                Some(&track),
                                                &self.autoplay_tx,
                                            );
                                        }
                                    }
                                    #[cfg(not(feature = "online"))]
                                    let _ = track;
                                }
                            }
                            QueueAdvance::NeedAutoplay { seed_track_id } => {
                                #[cfg(feature = "online")]
                                {
                                    if matches!(
                                        self.queue_engine.source(),
                                        QueueSource::Station { .. }
                                    ) {
                                        if maybe_spawn_station_continuation(
                                            &self.queue_engine,
                                            &mut self.station_cont_in_flight,
                                            true,
                                            &mut self.station_cont_play_when_ready,
                                            &mut self.station_last_empty_id,
                                            self.amp_client.as_ref(),
                                            self.library_signed_in,
                                            &self.station_next_tx,
                                        ) || self.station_cont_in_flight
                                        {
                                            let _ = self
                                                .ui_tx
                                                .send(UiUpdate::Status(
                                                    "Radio station fetching next tracks…"
                                                        .to_string(),
                                                ))
                                                .await;
                                        } else {
                                            let eng = Arc::clone(&self.engine);
                                            let _ = tokio::task::spawn_blocking(move || {
                                                eng.stop_and_drain()
                                            })
                                            .await;
                                            push_queue(
                                                &self.ui_tx,
                                                &self.mpris_upd_tx,
                                                &self.queue_engine,
                                                false,
                                            )
                                            .await;
                                            let _ = self
                                                .ui_tx
                                                .send(UiUpdate::Status(
                                                    "Playback completed".to_string(),
                                                ))
                                                .await;
                                        }
                                    } else {
                                        let seed_track = seed_track_id
                                            .as_deref()
                                            .and_then(|id| self.search_song_cache.get(id))
                                            .or_else(|| self.queue_engine.current_track())
                                            .or_else(|| self.queue_engine.history().first());
                                        if maybe_spawn_autoplay_prefill(
                                            &self.queue_engine,
                                            &mut self.autoplay_in_flight,
                                            true,
                                            &mut self.autoplay_play_when_ready,
                                            &mut self.last_autoplay_empty_seed,
                                            self.amp_client.as_ref(),
                                            &self.storefront,
                                            seed_track,
                                            &self.autoplay_tx,
                                        ) || self.autoplay_in_flight
                                        {
                                            let _ = self
                                                .ui_tx
                                                .send(UiUpdate::Status(
                                                    "∞ Autoplay fetching related tracks…"
                                                        .to_string(),
                                                ))
                                                .await;
                                        } else {
                                            let eng = Arc::clone(&self.engine);
                                            let _ = tokio::task::spawn_blocking(move || {
                                                eng.stop_and_drain()
                                            })
                                            .await;
                                            push_queue(
                                                &self.ui_tx,
                                                &self.mpris_upd_tx,
                                                &self.queue_engine,
                                                false,
                                            )
                                            .await;
                                            let _ = self
                                                .ui_tx
                                                .send(UiUpdate::Status(
                                                    "Playback completed".to_string(),
                                                ))
                                                .await;
                                        }
                                    }
                                }
                                #[cfg(not(feature = "online"))]
                                {
                                    let _ = seed_track_id;
                                    let eng = Arc::clone(&self.engine);
                                    let _ =
                                        tokio::task::spawn_blocking(move || eng.stop_and_drain())
                                            .await;
                                    push_queue(
                                        &self.ui_tx,
                                        &self.mpris_upd_tx,
                                        &self.queue_engine,
                                        false,
                                    )
                                    .await;
                                    let _ = self
                                        .ui_tx
                                        .send(UiUpdate::Status("Playback completed".to_string()))
                                        .await;
                                }
                            }
                            QueueAdvance::Stop => {
                                #[cfg(feature = "online")]
                                {
                                    if matches!(
                                        self.queue_engine.source(),
                                        QueueSource::Station { .. }
                                    ) && (maybe_spawn_station_continuation(
                                        &self.queue_engine,
                                        &mut self.station_cont_in_flight,
                                        true,
                                        &mut self.station_cont_play_when_ready,
                                        &mut self.station_last_empty_id,
                                        self.amp_client.as_ref(),
                                        self.library_signed_in,
                                        &self.station_next_tx,
                                    ) || self.station_cont_in_flight)
                                    {
                                        let _ = self
                                            .ui_tx
                                            .send(UiUpdate::Status(
                                                "Radio station fetching next tracks…".to_string(),
                                            ))
                                            .await;
                                        return LoopStep::SelectAgain;
                                    }
                                }
                                let eng = Arc::clone(&self.engine);
                                let _ =
                                    tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                                push_queue(
                                    &self.ui_tx,
                                    &self.mpris_upd_tx,
                                    &self.queue_engine,
                                    false,
                                )
                                .await;
                                let _ = self
                                    .ui_tx
                                    .send(UiUpdate::Status("Playback completed".to_string()))
                                    .await;
                            }
                        }
                    }
                    Ok(TrackEndReason::SeekRestartRequired(target_ms)) => {
                        #[cfg(feature = "online")]
                        {
                            if let Some(track) = self.queue_engine.current_track().cloned() {
                                self.active_session_id = self.active_session_id.wrapping_add(1);
                                start_track_session(
                                    self.active_session_id,
                                    track,
                                    target_ms,
                                    false,
                                    true,
                                    self.strict,
                                    self.volume,
                                    Arc::clone(&self.engine),
                                    &mut self.active_ctrl,
                                    &mut self.current_online_plan,
                                    &mut self.prefetch_task,
                                    &self.storefront,
                                    self.amp_client.as_ref(),
                                    self.http_client.as_ref(),
                                    &self.config.wrapper_url,
                                    &mut self.wrapper_client,
                                    self.prefetch_coord.as_ref(),
                                    &mut self.wrapper_state,
                                    &self.queue_engine,
                                    self.cache_store.as_ref(),
                                    &self.ui_tx,
                                    &self.mpris_upd_tx,
                                    &self.worker_done_tx,
                                )
                                .await;
                            }
                        }
                        #[cfg(not(feature = "online"))]
                        let _ = target_ms;
                    }
                    Ok(TrackEndReason::Cancelled) => {}
                    Err(err) => {
                        #[cfg(feature = "online")]
                        if let Some(prefetch) = self.prefetch_coord.as_ref()
                            && let Some(track) = self.queue_engine.current_track()
                        {
                            prefetch.invalidate_plan(&track.id).await;
                            prefetch.invalidate_temari(&track.id).await;
                            if self
                                .current_online_plan
                                .as_ref()
                                .is_some_and(|(id, _)| id == &track.id)
                            {
                                self.current_online_plan = None;
                            }
                        }
                        self.engine.snapshot_sender().send_modify(|s| {
                            s.state = PlaybackState::Error(err.clone());
                        });
                    }
                }
            }
        }
        LoopStep::FinishIteration
    }

    pub(super) async fn shutdown(&mut self, page: Option<&'static str>) {
        if let Some(normalized) = page.and_then(am_core::normalize_last_page_key) {
            self.config.last_page = Some(normalized.to_owned());
        }
        let snapshot = self.engine.controller().snapshot();
        if let Some(h) = self.sleep_timer_task.take() {
            h.abort();
        }
        let _ = self.sleep_after_current_track;
        #[cfg(feature = "online")]
        if let Some(h) = self.prefetch_task.take() {
            h.abort();
        }
        if let Some(ctrl) = self.active_ctrl.take() {
            ctrl.request_cancel();
        }
        while let Ok(update) = self.worker_done_rx.try_recv() {
            if let PlaybackWorkerOutcome::Started(track) = update {
                self.queue_engine.record_history(track);
            }
        }
        let session =
            capture_playback_session(&self.queue_engine, self.session_clock.as_ref(), &snapshot);
        if session != self.saved_session {
            save_playback_session(&self.playback_session_path, session).await;
        }
        persist_config_flush(&self.config, &self.config_path).await;
        let eng = Arc::clone(&self.engine);
        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
    }

    pub(super) async fn play_track(&mut self, track_id: String) {
        if let Some(existing_idx) = self
            .queue_engine
            .queue()
            .iter()
            .position(|t| t.id == track_id)
        {
            let track = self
                .queue_engine
                .select_index(existing_idx)
                .cloned()
                .expect("valid idx");
            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
            #[cfg(feature = "online")]
            {
                self.active_session_id = self.active_session_id.wrapping_add(1);
                start_track_session(
                    self.active_session_id,
                    track.clone(),
                    0,
                    false,
                    false,
                    self.strict,
                    self.volume,
                    Arc::clone(&self.engine),
                    &mut self.active_ctrl,
                    &mut self.current_online_plan,
                    &mut self.prefetch_task,
                    &self.storefront,
                    self.amp_client.as_ref(),
                    self.http_client.as_ref(),
                    &self.config.wrapper_url,
                    &mut self.wrapper_client,
                    self.prefetch_coord.as_ref(),
                    &mut self.wrapper_state,
                    &self.queue_engine,
                    self.cache_store.as_ref(),
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.worker_done_tx,
                )
                .await;
                if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
                    maybe_spawn_station_continuation(
                        &self.queue_engine,
                        &mut self.station_cont_in_flight,
                        false,
                        &mut self.station_cont_play_when_ready,
                        &mut self.station_last_empty_id,
                        self.amp_client.as_ref(),
                        self.library_signed_in,
                        &self.station_next_tx,
                    );
                } else {
                    maybe_spawn_autoplay_prefill(
                        &self.queue_engine,
                        &mut self.autoplay_in_flight,
                        false,
                        &mut self.autoplay_play_when_ready,
                        &mut self.last_autoplay_empty_seed,
                        self.amp_client.as_ref(),
                        &self.storefront,
                        Some(&track),
                        &self.autoplay_tx,
                    );
                }
            }
            #[cfg(not(feature = "online"))]
            let _ = track;
        } else if let Some(track) = self.search_song_cache.get(&track_id).cloned() {
            #[cfg(feature = "online")]
            {
                self.last_autoplay_empty_seed = None;
            }
            self.queue_engine.enqueue_or_focus(track.clone());
            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
            #[cfg(feature = "online")]
            {
                self.active_session_id = self.active_session_id.wrapping_add(1);
                start_track_session(
                    self.active_session_id,
                    track.clone(),
                    0,
                    false,
                    false,
                    self.strict,
                    self.volume,
                    Arc::clone(&self.engine),
                    &mut self.active_ctrl,
                    &mut self.current_online_plan,
                    &mut self.prefetch_task,
                    &self.storefront,
                    self.amp_client.as_ref(),
                    self.http_client.as_ref(),
                    &self.config.wrapper_url,
                    &mut self.wrapper_client,
                    self.prefetch_coord.as_ref(),
                    &mut self.wrapper_state,
                    &self.queue_engine,
                    self.cache_store.as_ref(),
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.worker_done_tx,
                )
                .await;
                if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
                    maybe_spawn_station_continuation(
                        &self.queue_engine,
                        &mut self.station_cont_in_flight,
                        false,
                        &mut self.station_cont_play_when_ready,
                        &mut self.station_last_empty_id,
                        self.amp_client.as_ref(),
                        self.library_signed_in,
                        &self.station_next_tx,
                    );
                } else {
                    maybe_spawn_autoplay_prefill(
                        &self.queue_engine,
                        &mut self.autoplay_in_flight,
                        false,
                        &mut self.autoplay_play_when_ready,
                        &mut self.last_autoplay_empty_seed,
                        self.amp_client.as_ref(),
                        &self.storefront,
                        Some(&track),
                        &self.autoplay_tx,
                    );
                }
            }
        }
    }

    pub(super) async fn enqueue_track(&mut self, track_id: String, next: bool) {
        if let Some(track) = self
            .search_song_cache
            .get(&track_id)
            .or_else(|| {
                self.queue_engine
                    .history()
                    .iter()
                    .find(|track| track.id == track_id)
            })
            .cloned()
        {
            let title = track.title.clone();
            if next {
                self.queue_engine.push_next(track);
            } else {
                self.queue_engine.push(track);
            }
            push_queue(
                &self.ui_tx,
                &self.mpris_upd_tx,
                &self.queue_engine,
                self.active_ctrl.is_some(),
            )
            .await;
            let message = if next {
                format!("Playing \"{title}\" next")
            } else {
                format!("Added \"{title}\" to queue")
            };
            let _ = self.ui_tx.send(UiUpdate::Toast(message)).await;
        }
    }

    pub(super) async fn play_collection(&mut self, action: &BackendAction, collection_id: &String) {
        #[cfg(feature = "online")]
        if let Some(col) = self.lib_cache.collection(collection_id)
            && !col.tracks.is_empty()
        {
            let (is_shuffle, req_index) = match action {
                BackendAction::PlayCollection { .. } => (false, Some(0)),
                BackendAction::ShuffleCollection { .. } => (true, None),
                BackendAction::PlayCollectionTrack { track_index, .. } => {
                    (false, Some(*track_index))
                }
                _ => unreachable!(),
            };
            self.last_autoplay_empty_seed = None;
            if is_shuffle && !self.queue_engine.controls().shuffle {
                self.queue_engine.set_shuffle(true);
                let next_controls = self.queue_engine.controls();
                self.config.set_playback_controls(next_controls);
                persist_config_async(&self.config, &self.config_path);
                let _ = self
                    .ui_tx
                    .send(UiUpdate::PlaybackControls(next_controls))
                    .await;
                let _ = self
                    .mpris_upd_tx
                    .send(MprisUpdate::PlaybackControls(next_controls))
                    .await;
            }
            let tracks: Vec<QueueTrack> = col
                .tracks
                .iter()
                .map(QueueTrack::from_catalog_song)
                .collect();
            let source = match col.kind {
                CatalogCollectionKind::Album => QueueSource::Album(col.name.clone()),
                CatalogCollectionKind::Playlist => QueueSource::Playlist(col.name.clone()),
            };
            if let Some(idx) = req_index {
                let clamped = idx.min(tracks.len().saturating_sub(1));
                self.queue_engine
                    .replace_queue_with_source(tracks, Some(clamped), source);
            } else {
                self.queue_engine
                    .replace_queue_with_source(tracks, None, source);
                let first_idx = self
                    .queue_engine
                    .ordered_display_indices()
                    .first()
                    .copied()
                    .unwrap_or(0);
                let _ = self.queue_engine.select_index(first_idx);
            }
            let chosen = self
                .queue_engine
                .current_track()
                .cloned()
                .expect("non-empty");
            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
            self.active_session_id = self.active_session_id.wrapping_add(1);
            start_track_session(
                self.active_session_id,
                chosen.clone(),
                0,
                false,
                false,
                self.strict,
                self.volume,
                Arc::clone(&self.engine),
                &mut self.active_ctrl,
                &mut self.current_online_plan,
                &mut self.prefetch_task,
                &self.storefront,
                self.amp_client.as_ref(),
                self.http_client.as_ref(),
                &self.config.wrapper_url,
                &mut self.wrapper_client,
                self.prefetch_coord.as_ref(),
                &mut self.wrapper_state,
                &self.queue_engine,
                self.cache_store.as_ref(),
                &self.ui_tx,
                &self.mpris_upd_tx,
                &self.worker_done_tx,
            )
            .await;
            maybe_spawn_autoplay_prefill(
                &self.queue_engine,
                &mut self.autoplay_in_flight,
                false,
                &mut self.autoplay_play_when_ready,
                &mut self.last_autoplay_empty_seed,
                self.amp_client.as_ref(),
                &self.storefront,
                Some(&chosen),
                &self.autoplay_tx,
            );
        } else if let Some(amp) = self.amp_client.as_ref() {
            let op = match action {
                BackendAction::PlayCollection { .. } => CollectionContextOp::Play,
                BackendAction::ShuffleCollection { .. } => CollectionContextOp::Shuffle,
                BackendAction::PlayCollectionTrack { track_index, .. } => {
                    CollectionContextOp::PlayTrack(*track_index)
                }
                _ => unreachable!(),
            };
            let kind = self
                .lib_cache
                .collection_kinds
                .get(collection_id)
                .map(|k| match k {
                    SearchResultKind::Playlist => CatalogCollectionKind::Playlist,
                    _ => CatalogCollectionKind::Album,
                })
                .unwrap_or_else(|| infer_collection_kind_from_id(collection_id, None));
            spawn_collection_context_fetch(
                Arc::clone(amp),
                self.storefront.clone(),
                collection_id.clone(),
                kind,
                op,
                self.backend_tx.clone(),
                self.ui_tx.clone(),
            );
        }
        #[cfg(not(feature = "online"))]
        let _ = (action, collection_id);
    }

    pub(super) async fn enqueue_collection(&mut self, collection_id: String) {
        #[cfg(feature = "online")]
        if let Some(col) = self.lib_cache.collection(&collection_id) {
            let added = self
                .queue_engine
                .extend(col.tracks.iter().map(QueueTrack::from_catalog_song));
            push_queue(
                &self.ui_tx,
                &self.mpris_upd_tx,
                &self.queue_engine,
                self.active_ctrl.is_some(),
            )
            .await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(format!("Queued {added} tracks")))
                .await;
        } else if let Some(amp) = self.amp_client.as_ref() {
            let kind = self
                .lib_cache
                .collection_kinds
                .get(&collection_id)
                .map(|k| match k {
                    SearchResultKind::Playlist => CatalogCollectionKind::Playlist,
                    _ => CatalogCollectionKind::Album,
                })
                .unwrap_or_else(|| infer_collection_kind_from_id(&collection_id, None));
            spawn_collection_context_fetch(
                Arc::clone(amp),
                self.storefront.clone(),
                collection_id,
                kind,
                CollectionContextOp::EnqueueLast,
                self.backend_tx.clone(),
                self.ui_tx.clone(),
            );
        }
        #[cfg(not(feature = "online"))]
        let _ = collection_id;
    }

    pub(super) async fn enqueue_collection_next(
        &mut self,
        collection_id: String,
        is_playlist: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(col) = self.lib_cache.collection(&collection_id) {
            let tracks: Vec<QueueTrack> = col
                .tracks
                .iter()
                .map(QueueTrack::from_catalog_song)
                .collect();
            for track in tracks.into_iter().rev() {
                self.queue_engine.push_next(track);
            }
            push_queue(
                &self.ui_tx,
                &self.mpris_upd_tx,
                &self.queue_engine,
                self.active_ctrl.is_some(),
            )
            .await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    am_core::tr("Queued tracks to play next").to_string(),
                ))
                .await;
        } else if let Some(amp) = self.amp_client.as_ref() {
            let kind = infer_collection_kind_from_id(&collection_id, Some(is_playlist));
            spawn_collection_context_fetch(
                Arc::clone(amp),
                self.storefront.clone(),
                collection_id,
                kind,
                CollectionContextOp::EnqueueNext,
                self.backend_tx.clone(),
                self.ui_tx.clone(),
            );
        }
        #[cfg(not(feature = "online"))]
        let _ = (collection_id, is_playlist);
    }

    pub(super) async fn clear_queue(&mut self) {
        #[cfg(feature = "online")]
        {
            self.last_autoplay_empty_seed = None;
            if let Some(h) = self.prefetch_task.take() {
                h.abort();
            }
        }
        self.queue_engine.clear();
        self.active_session_id = self.active_session_id.wrapping_add(1);
        if let Some(ctrl) = self.active_ctrl.take() {
            ctrl.request_cancel();
        }
        let eng = Arc::clone(&self.engine);
        let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
        push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false).await;
        let _ = self
            .ui_tx
            .send(UiUpdate::Toast("Cleared queue".to_string()))
            .await;
    }

    pub(super) async fn set_shuffle(&mut self, enabled: bool) {
        self.queue_engine.set_shuffle(enabled);
        let next_controls = self.queue_engine.controls();
        self.config.set_playback_controls(next_controls);
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::PlaybackControls(next_controls))
            .await;
        let _ = self
            .mpris_upd_tx
            .send(MprisUpdate::PlaybackControls(next_controls))
            .await;
        push_queue(
            &self.ui_tx,
            &self.mpris_upd_tx,
            &self.queue_engine,
            self.active_ctrl.is_some(),
        )
        .await;
        let _ = self
            .ui_tx
            .send(UiUpdate::Status(format!(
                "Shuffle: {}",
                if enabled { "On" } else { "Off" }
            )))
            .await;
    }

    pub(super) async fn change_repeat_mode(&mut self, action: BackendAction) {
        let next_repeat = match action {
            BackendAction::CycleRepeatMode => self.queue_engine.controls().repeat.next_mode(),
            BackendAction::SetRepeatMode(r) => r,
            _ => unreachable!(),
        };
        self.queue_engine.set_repeat(next_repeat);
        let next_controls = self.queue_engine.controls();
        self.config.set_playback_controls(next_controls);
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::PlaybackControls(next_controls))
            .await;
        let _ = self
            .mpris_upd_tx
            .send(MprisUpdate::PlaybackControls(next_controls))
            .await;
        push_queue(
            &self.ui_tx,
            &self.mpris_upd_tx,
            &self.queue_engine,
            self.active_ctrl.is_some(),
        )
        .await;
        let _ = self
            .ui_tx
            .send(UiUpdate::Status(next_repeat.display_label().to_string()))
            .await;
        #[cfg(feature = "online")]
        if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
            maybe_spawn_station_continuation(
                &self.queue_engine,
                &mut self.station_cont_in_flight,
                false,
                &mut self.station_cont_play_when_ready,
                &mut self.station_last_empty_id,
                self.amp_client.as_ref(),
                self.library_signed_in,
                &self.station_next_tx,
            );
        } else if let Some(cur) = self.queue_engine.current_track().cloned() {
            maybe_spawn_autoplay_prefill(
                &self.queue_engine,
                &mut self.autoplay_in_flight,
                false,
                &mut self.autoplay_play_when_ready,
                &mut self.last_autoplay_empty_seed,
                self.amp_client.as_ref(),
                &self.storefront,
                Some(&cur),
                &self.autoplay_tx,
            );
        }
    }

    pub(super) async fn play_queue_index(&mut self, idx: usize) {
        if let Some(track) = self.queue_engine.play_queue_index(idx).cloned() {
            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
            #[cfg(feature = "online")]
            {
                self.active_session_id = self.active_session_id.wrapping_add(1);
                start_track_session(
                    self.active_session_id,
                    track.clone(),
                    0,
                    false,
                    false,
                    self.strict,
                    self.volume,
                    Arc::clone(&self.engine),
                    &mut self.active_ctrl,
                    &mut self.current_online_plan,
                    &mut self.prefetch_task,
                    &self.storefront,
                    self.amp_client.as_ref(),
                    self.http_client.as_ref(),
                    &self.config.wrapper_url,
                    &mut self.wrapper_client,
                    self.prefetch_coord.as_ref(),
                    &mut self.wrapper_state,
                    &self.queue_engine,
                    self.cache_store.as_ref(),
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.worker_done_tx,
                )
                .await;
                if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
                    maybe_spawn_station_continuation(
                        &self.queue_engine,
                        &mut self.station_cont_in_flight,
                        false,
                        &mut self.station_cont_play_when_ready,
                        &mut self.station_last_empty_id,
                        self.amp_client.as_ref(),
                        self.library_signed_in,
                        &self.station_next_tx,
                    );
                } else {
                    maybe_spawn_autoplay_prefill(
                        &self.queue_engine,
                        &mut self.autoplay_in_flight,
                        false,
                        &mut self.autoplay_play_when_ready,
                        &mut self.last_autoplay_empty_seed,
                        self.amp_client.as_ref(),
                        &self.storefront,
                        Some(&track),
                        &self.autoplay_tx,
                    );
                }
            }
            #[cfg(not(feature = "online"))]
            let _ = track;
        }
    }

    pub(super) async fn remove_queue_index(&mut self, idx: usize) {
        match self.queue_engine.remove_at(idx) {
            RemoveQueueOutcome::RemovedCurrentAdvance(_) => {
                if let Some(track) = self.queue_engine.current_track().cloned() {
                    push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
                    #[cfg(feature = "online")]
                    {
                        self.active_session_id = self.active_session_id.wrapping_add(1);
                        start_track_session(
                            self.active_session_id,
                            track.clone(),
                            0,
                            false,
                            false,
                            self.strict,
                            self.volume,
                            Arc::clone(&self.engine),
                            &mut self.active_ctrl,
                            &mut self.current_online_plan,
                            &mut self.prefetch_task,
                            &self.storefront,
                            self.amp_client.as_ref(),
                            self.http_client.as_ref(),
                            &self.config.wrapper_url,
                            &mut self.wrapper_client,
                            self.prefetch_coord.as_ref(),
                            &mut self.wrapper_state,
                            &self.queue_engine,
                            self.cache_store.as_ref(),
                            &self.ui_tx,
                            &self.mpris_upd_tx,
                            &self.worker_done_tx,
                        )
                        .await;
                        maybe_spawn_autoplay_prefill(
                            &self.queue_engine,
                            &mut self.autoplay_in_flight,
                            false,
                            &mut self.autoplay_play_when_ready,
                            &mut self.last_autoplay_empty_seed,
                            self.amp_client.as_ref(),
                            &self.storefront,
                            Some(&track),
                            &self.autoplay_tx,
                        );
                    }
                    #[cfg(not(feature = "online"))]
                    let _ = track;
                }
            }
            RemoveQueueOutcome::RemovedCurrentEmpty => {
                self.active_session_id = self.active_session_id.wrapping_add(1);
                if let Some(ctrl) = self.active_ctrl.take() {
                    ctrl.request_cancel();
                }
                let eng = Arc::clone(&self.engine);
                let _ = tokio::task::spawn_blocking(move || eng.stop_and_drain()).await;
                push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, false).await;
            }
            RemoveQueueOutcome::RemovedOther => {
                push_queue(
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.queue_engine,
                    self.active_ctrl.is_some(),
                )
                .await;
                #[cfg(feature = "online")]
                if let Some(cur) = self.queue_engine.current_track().cloned() {
                    maybe_spawn_autoplay_prefill(
                        &self.queue_engine,
                        &mut self.autoplay_in_flight,
                        false,
                        &mut self.autoplay_play_when_ready,
                        &mut self.last_autoplay_empty_seed,
                        self.amp_client.as_ref(),
                        &self.storefront,
                        Some(&cur),
                        &self.autoplay_tx,
                    );
                }
            }
            RemoveQueueOutcome::OutOfBounds => {}
        }
    }

    pub(super) async fn move_queue_index(
        &mut self,
        from: usize,
        to: usize,
        promote_to_manual: bool,
        expected: Vec<(usize, String)>,
    ) {
        if apply_queue_move(
            &mut self.queue_engine,
            &expected,
            from,
            to,
            promote_to_manual,
        ) {
            self.save_session_now = true;
        }
        // Reconcile the optimistic drop even if the queue changed during the drag.
        push_queue(
            &self.ui_tx,
            &self.mpris_upd_tx,
            &self.queue_engine,
            self.active_ctrl.is_some(),
        )
        .await;
    }

    pub(super) async fn replay_history_track(&mut self, track_id: String) {
        let track_opt = self
            .queue_engine
            .history()
            .iter()
            .find(|t| t.id == track_id)
            .cloned()
            .or_else(|| self.search_song_cache.get(&track_id).cloned());
        if let Some(track) = track_opt {
            self.search_song_cache
                .insert(track.id.clone(), track.clone());
            self.queue_engine.replay_history_track(track.clone());
            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
            #[cfg(feature = "online")]
            {
                self.last_autoplay_empty_seed = None;
                self.active_session_id = self.active_session_id.wrapping_add(1);
                start_track_session(
                    self.active_session_id,
                    track.clone(),
                    0,
                    false,
                    false,
                    self.strict,
                    self.volume,
                    Arc::clone(&self.engine),
                    &mut self.active_ctrl,
                    &mut self.current_online_plan,
                    &mut self.prefetch_task,
                    &self.storefront,
                    self.amp_client.as_ref(),
                    self.http_client.as_ref(),
                    &self.config.wrapper_url,
                    &mut self.wrapper_client,
                    self.prefetch_coord.as_ref(),
                    &mut self.wrapper_state,
                    &self.queue_engine,
                    self.cache_store.as_ref(),
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.worker_done_tx,
                )
                .await;
                if matches!(self.queue_engine.source(), QueueSource::Station { .. }) {
                    maybe_spawn_station_continuation(
                        &self.queue_engine,
                        &mut self.station_cont_in_flight,
                        false,
                        &mut self.station_cont_play_when_ready,
                        &mut self.station_last_empty_id,
                        self.amp_client.as_ref(),
                        self.library_signed_in,
                        &self.station_next_tx,
                    );
                } else {
                    maybe_spawn_autoplay_prefill(
                        &self.queue_engine,
                        &mut self.autoplay_in_flight,
                        false,
                        &mut self.autoplay_play_when_ready,
                        &mut self.last_autoplay_empty_seed,
                        self.amp_client.as_ref(),
                        &self.storefront,
                        Some(&track),
                        &self.autoplay_tx,
                    );
                }
            }
        }
    }

    pub(super) async fn remove_history_index(&mut self, idx: usize) {
        if self.queue_engine.remove_history_at(idx).is_some() {
            self.save_session_now = true;
            push_playback_history(&self.ui_tx, &self.queue_engine).await;
        }
    }

    pub(super) async fn clear_history(&mut self) {
        self.queue_engine.clear_history();
        self.save_session_now = true;
        push_playback_history(&self.ui_tx, &self.queue_engine).await;
        let _ = self
            .ui_tx
            .send(UiUpdate::Toast("Cleared playback history".to_string()))
            .await;
    }

    pub(super) async fn resume_or_start_queue(&mut self) -> LoopStep {
        if let Some(ctrl) = self.active_ctrl.as_ref() {
            ctrl.set_paused(false);
            let _ = self.engine.set_paused(false);
            return LoopStep::SelectAgain;
        }
        let start_idx = self
            .queue_engine
            .current_index()
            .or_else(|| (!self.queue_engine.is_empty()).then_some(0));
        if let Some(idx) = start_idx
            && let Some(track) = self.queue_engine.select_index(idx).cloned()
        {
            push_queue(&self.ui_tx, &self.mpris_upd_tx, &self.queue_engine, true).await;
            #[cfg(feature = "online")]
            {
                let seek_ms = paused_resume_position(&self.engine, &track);
                self.active_session_id = self.active_session_id.wrapping_add(1);
                start_track_session(
                    self.active_session_id,
                    track,
                    seek_ms,
                    false,
                    false,
                    self.strict,
                    self.volume,
                    Arc::clone(&self.engine),
                    &mut self.active_ctrl,
                    &mut self.current_online_plan,
                    &mut self.prefetch_task,
                    &self.storefront,
                    self.amp_client.as_ref(),
                    self.http_client.as_ref(),
                    &self.config.wrapper_url,
                    &mut self.wrapper_client,
                    self.prefetch_coord.as_ref(),
                    &mut self.wrapper_state,
                    &self.queue_engine,
                    self.cache_store.as_ref(),
                    &self.ui_tx,
                    &self.mpris_upd_tx,
                    &self.worker_done_tx,
                )
                .await;
            }
            #[cfg(not(feature = "online"))]
            let _ = track;
        }
        LoopStep::FinishIteration
    }

    pub(super) async fn set_audio_quality_priority(
        &mut self,
        priority: am_core::AudioQualityPriority,
    ) {
        self.config.audio_quality_priority = priority;
        self.engine.set_audio_preferences(
            self.config.audio_quality_priority,
            self.config.hdmi_passthrough_enabled,
        );
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::AtmosPreferences {
                audio_quality_priority: self.config.audio_quality_priority,
                hdmi_passthrough_enabled: self.config.hdmi_passthrough_enabled,
            })
            .await;
    }

    pub(super) async fn switch_current_track_quality(
        &mut self,
        tier: am_core::AudioQualityPriority,
    ) {
        #[cfg(feature = "online")]
        if let Some(track) = self
            .queue_engine
            .current_track()
            .filter(|t| !am_core::is_live_track_id(&t.id))
            .cloned()
        {
            let snap = self.engine.controller().snapshot();
            let resume_ms = seekable_position(
                clock_position_ms(self.engine.clock_reader().as_ref()),
                track.duration_ms,
            );
            if let Some((id, plan)) = self.current_online_plan.as_ref()
                && id == &track.id
            {
                let switching_state = build_track_quality_state(&track.id, plan, Some(tier), true);
                let _ = self
                    .ui_tx
                    .send(UiUpdate::TrackQualityState(Some(switching_state)))
                    .await;
            }
            // 仅临时切换当前曲目流，绝不修改全局 config.audio_quality_priority
            self.current_online_plan = None;
            self.active_session_id = self.active_session_id.wrapping_add(1);
            let was_paused = matches!(snap.state, PlaybackState::Paused);
            start_track_session_with_quality(
                self.active_session_id,
                track,
                resume_ms,
                false,
                true,
                self.strict,
                self.volume,
                Some(tier),
                was_paused,
                Arc::clone(&self.engine),
                &mut self.active_ctrl,
                &mut self.current_online_plan,
                &mut self.prefetch_task,
                &self.storefront,
                self.amp_client.as_ref(),
                self.http_client.as_ref(),
                &self.config.wrapper_url,
                &mut self.wrapper_client,
                self.prefetch_coord.as_ref(),
                &mut self.wrapper_state,
                &self.queue_engine,
                self.cache_store.as_ref(),
                &self.ui_tx,
                &self.mpris_upd_tx,
                &self.worker_done_tx,
            )
            .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = tier;
        }
    }

    pub(super) async fn set_atmos_output_mode(&mut self, mode: am_core::AtmosOutputMode) {
        self.config.atmos_output_mode = mode;
        self.config.atmos_route_mode = mode.to_output_route_mode();
        self.engine.set_atmos_output_mode(mode);
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::AtmosOutputConfig {
                mode: self.config.atmos_output_mode,
                custom_hrtf_name: self.config.custom_hrtf_name.clone(),
                custom_speaker_layout_name: self.config.custom_speaker_layout_name.clone(),
            })
            .await;
    }

    pub(super) async fn import_custom_hrtf(&mut self, src_path: PathBuf) {
        let copy_res = tokio::task::spawn_blocking(move || {
            let dst = HesperConfig::managed_custom_hrtf_path()?;
            HesperConfig::copy_managed_file(&src_path, &dst)?;
            let orig_name = src_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("custom.sofa")
                .to_string();
            Ok::<String, std::io::Error>(orig_name)
        })
        .await;
        match copy_res {
            Ok(Ok(orig_name)) => {
                self.config.custom_hrtf_name = Some(orig_name.clone());
                persist_config_async(&self.config, &self.config_path);
                let _ = self
                    .ui_tx
                    .send(UiUpdate::AtmosOutputConfig {
                        mode: self.config.atmos_output_mode,
                        custom_hrtf_name: self.config.custom_hrtf_name.clone(),
                        custom_speaker_layout_name: self.config.custom_speaker_layout_name.clone(),
                    })
                    .await;
                let msg = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
                    format!("已导入自定义 HRTF：{orig_name}")
                } else {
                    format!("Imported custom HRTF: {orig_name}")
                };
                let _ = self.ui_tx.send(UiUpdate::Toast(msg)).await;
            }
            Ok(Err(e)) => {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(format!("Failed to import HRTF: {e}")))
                    .await;
            }
            Err(e) => {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(format!("HRTF import task failed: {e}")))
                    .await;
            }
        }
    }

    pub(super) async fn reset_custom_hrtf(&mut self) {
        let _ = tokio::task::spawn_blocking(|| {
            if let Ok(dst) = HesperConfig::managed_custom_hrtf_path() {
                let _ = HesperConfig::remove_managed_file(&dst);
            }
        })
        .await;
        self.config.custom_hrtf_name = None;
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::AtmosOutputConfig {
                mode: self.config.atmos_output_mode,
                custom_hrtf_name: None,
                custom_speaker_layout_name: self.config.custom_speaker_layout_name.clone(),
            })
            .await;
    }

    pub(super) async fn import_custom_speaker_layout(&mut self, src_path: PathBuf) {
        let copy_res = tokio::task::spawn_blocking(move || {
            let dst = HesperConfig::managed_custom_speaker_layout_path()?;
            HesperConfig::copy_managed_file(&src_path, &dst)?;
            let orig_name = src_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("custom.yaml")
                .to_string();
            Ok::<String, std::io::Error>(orig_name)
        })
        .await;
        match copy_res {
            Ok(Ok(orig_name)) => {
                self.config.custom_speaker_layout_name = Some(orig_name.clone());
                persist_config_async(&self.config, &self.config_path);
                let _ = self
                    .ui_tx
                    .send(UiUpdate::AtmosOutputConfig {
                        mode: self.config.atmos_output_mode,
                        custom_hrtf_name: self.config.custom_hrtf_name.clone(),
                        custom_speaker_layout_name: self.config.custom_speaker_layout_name.clone(),
                    })
                    .await;
                let msg = if am_core::active_language() == am_core::ResolvedLanguage::ZhCn {
                    format!("已导入自定义扬声器布局：{orig_name}")
                } else {
                    format!("Imported custom speaker layout: {orig_name}")
                };
                let _ = self.ui_tx.send(UiUpdate::Toast(msg)).await;
            }
            Ok(Err(e)) => {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(format!(
                        "Failed to import speaker layout: {e}"
                    )))
                    .await;
            }
            Err(e) => {
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(format!(
                        "Speaker layout import task failed: {e}"
                    )))
                    .await;
            }
        }
    }

    pub(super) async fn reset_custom_speaker_layout(&mut self) {
        let _ = tokio::task::spawn_blocking(|| {
            if let Ok(dst) = HesperConfig::managed_custom_speaker_layout_path() {
                let _ = HesperConfig::remove_managed_file(&dst);
            }
        })
        .await;
        self.config.custom_speaker_layout_name = None;
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::AtmosOutputConfig {
                mode: self.config.atmos_output_mode,
                custom_hrtf_name: self.config.custom_hrtf_name.clone(),
                custom_speaker_layout_name: None,
            })
            .await;
    }

    pub(super) async fn set_hdmi_passthrough_enabled(&mut self, enabled: bool) {
        self.config.hdmi_passthrough_enabled = enabled;
        self.engine.set_audio_preferences(
            self.config.audio_quality_priority,
            self.config.hdmi_passthrough_enabled,
        );
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::AtmosPreferences {
                audio_quality_priority: self.config.audio_quality_priority,
                hdmi_passthrough_enabled: self.config.hdmi_passthrough_enabled,
            })
            .await;
    }

    pub(super) async fn set_lyrics_blend_plus_lighter(&mut self, enabled: bool) {
        self.config.lyrics_blend_plus_lighter = enabled;
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::LyricsBlendPlusLighter(enabled))
            .await;
    }

    pub(super) async fn set_lyrics_show_translations(&mut self, show: bool) {
        self.config.lyrics_show_translations = show;
        persist_config_async(&self.config, &self.config_path);
        let _ = self
            .ui_tx
            .send(UiUpdate::LyricsShowTranslations(show))
            .await;
    }

    pub(super) async fn set_lyrics_offset(
        &mut self,
        sink_node_name: String,
        mode: OutputRouteMode,
        offset_ms: i32,
    ) {
        let target_sink = if sink_node_name.trim().is_empty() {
            self.active_sink_name.clone()
        } else {
            sink_node_name
        };
        self.config
            .lyrics_offsets
            .set_ms(target_sink, mode, offset_ms);
        persist_config_async(&self.config, &self.config_path);
        let state = OffsetState::for_device(
            &self.active_sink_name,
            self.active_route_mode,
            &self.config.lyrics_offsets,
        );
        let _ = self.ui_tx.send(UiUpdate::DeviceOffset(state)).await;
    }

    pub(super) async fn set_track_favorite(
        &mut self,
        track_id: String,
        favorite: bool,
        rating_op_seq: u64,
        prev_favorite: bool,
        prev_disliked: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let mut_tx = self.lib_mutation_tx.clone();
            let session = self.active_session_id;
            tokio::spawn(async move {
                let res = if favorite {
                    amp.love_song(&track_id).await
                } else {
                    amp.unlove_song(&track_id).await
                };
                match res {
                    Ok(()) => {
                        let _ = mut_tx
                            .send(LibraryMutationEvent::ChangedTrackFavorite)
                            .await;
                        let _ = ui
                            .send(UiUpdate::TrackRatingLoaded {
                                session_id: session,
                                track_id,
                                rating_op_seq: Some(rating_op_seq),
                                favorite,
                                disliked: false,
                            })
                            .await;
                        let _ = ui
                            .send(UiUpdate::Toast(if favorite {
                                "已添加到喜爱".to_string()
                            } else {
                                "已取消喜爱".to_string()
                            }))
                            .await;
                    }
                    Err(e) => {
                        let _ = ui
                            .send(UiUpdate::TrackRatingLoaded {
                                session_id: session,
                                track_id,
                                rating_op_seq: Some(rating_op_seq),
                                favorite: prev_favorite,
                                disliked: prev_disliked,
                            })
                            .await;
                        let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::TrackRatingLoaded {
                    session_id: self.active_session_id,
                    track_id,
                    rating_op_seq: Some(rating_op_seq),
                    favorite: prev_favorite,
                    disliked: prev_disliked,
                })
                .await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "请先登录 Apple Music 账号后再操作喜爱".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = favorite;
            let _ = self
                .ui_tx
                .send(UiUpdate::TrackRatingLoaded {
                    session_id: self.active_session_id,
                    track_id,
                    rating_op_seq: Some(rating_op_seq),
                    favorite: prev_favorite,
                    disliked: prev_disliked,
                })
                .await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("离线构建不支持在线喜爱操作".to_string()))
                .await;
        }
    }

    pub(super) async fn set_track_disliked(
        &mut self,
        track_id: String,
        disliked: bool,
        rating_op_seq: u64,
        prev_favorite: bool,
        prev_disliked: bool,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let session = self.active_session_id;
            tokio::spawn(async move {
                let res = if disliked {
                    amp.dislike_song(&track_id).await
                } else {
                    amp.delete_song_rating(&track_id).await
                };
                match res {
                    Ok(()) => {
                        let _ = ui
                            .send(UiUpdate::TrackRatingLoaded {
                                session_id: session,
                                track_id,
                                rating_op_seq: Some(rating_op_seq),
                                favorite: false,
                                disliked,
                            })
                            .await;
                        let _ = ui
                            .send(UiUpdate::Toast(if disliked {
                                "已标记减少推荐".to_string()
                            } else {
                                "已取消减少推荐".to_string()
                            }))
                            .await;
                    }
                    Err(e) => {
                        let _ = ui
                            .send(UiUpdate::TrackRatingLoaded {
                                session_id: session,
                                track_id,
                                rating_op_seq: Some(rating_op_seq),
                                favorite: prev_favorite,
                                disliked: prev_disliked,
                            })
                            .await;
                        let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                    }
                }
            });
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::TrackRatingLoaded {
                    session_id: self.active_session_id,
                    track_id,
                    rating_op_seq: Some(rating_op_seq),
                    favorite: prev_favorite,
                    disliked: prev_disliked,
                })
                .await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast(
                    "请先登录 Apple Music 账号后再操作减少推荐".to_string(),
                ))
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = disliked;
            let _ = self
                .ui_tx
                .send(UiUpdate::TrackRatingLoaded {
                    session_id: self.active_session_id,
                    track_id,
                    rating_op_seq: Some(rating_op_seq),
                    favorite: prev_favorite,
                    disliked: prev_disliked,
                })
                .await;
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("离线构建不支持减少推荐操作".to_string()))
                .await;
        }
    }

    pub(super) async fn sync_track_rows(
        &mut self,
        ids: Vec<String>,
        sync_favorites: bool,
        revision: u64,
        account_epoch: u64,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                let (rating_error, library_error) = tokio::join!(
                    async {
                        if !sync_favorites {
                            return None;
                        }
                        match amp.fetch_favorite_song_ids(&ids).await {
                            Ok(ratings) => {
                                let favorites = ids
                                    .iter()
                                    .map(|id| (id.clone(), ratings.contains(id)))
                                    .collect();
                                let _ = ui.try_send(UiUpdate::TrackRowsSynced {
                                    favorites,
                                    library_ids: Vec::new(),
                                    revision,
                                    account_epoch,
                                });
                                None
                            }
                            Err(error) => Some(error),
                        }
                    },
                    async {
                        match amp.fetch_library_song_ids(&ids).await {
                            Ok(library) => {
                                // Keep relationships supplied by the listing when the lookup omits them.
                                let library_ids = library
                                    .into_iter()
                                    .map(|(id, library_id)| (id, Some(library_id)))
                                    .collect();
                                let _ = ui.try_send(UiUpdate::TrackRowsSynced {
                                    favorites: Vec::new(),
                                    library_ids,
                                    revision,
                                    account_epoch,
                                });
                                None
                            }
                            Err(error) => Some(error),
                        }
                    },
                );
                if let Some(error) = rating_error
                    .iter()
                    .chain(library_error.iter())
                    .find(|error| error.is_auth_expired())
                {
                    let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                }
            });
        }
        #[cfg(not(feature = "online"))]
        let _ = (ids, sync_favorites, revision, account_epoch);
    }

    pub(super) async fn set_track_favorite_from_list(
        &mut self,
        track_id: String,
        favorite: bool,
        revision: u64,
        session: Option<(u64, u64, bool)>,
    ) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref().filter(|_| self.library_signed_in) {
            let amp = Arc::clone(amp);
            let ui = self.ui_tx.clone();
            let mut_tx = self.lib_mutation_tx.clone();
            tokio::spawn(async move {
                let result = if favorite {
                    amp.love_song(&track_id).await
                } else {
                    amp.unlove_song(&track_id).await
                };
                if let Err(error) = result {
                    let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                    return;
                }
                let _ = ui
                    .send(UiUpdate::ListFavoriteChanged {
                        track_id,
                        favorite,
                        revision,
                        session: session
                            .map(|(id, sequence, disliked)| (id, sequence, disliked && !favorite)),
                    })
                    .await;
                let _ = mut_tx
                    .send(LibraryMutationEvent::ChangedTrackFavorite)
                    .await;
            });
        } else {
            let _ = self
                .ui_tx
                .send(UiUpdate::Toast("Sign in to change Favorites".into()))
                .await;
        }
        #[cfg(not(feature = "online"))]
        let _ = (track_id, favorite, revision, session);
    }

    pub(super) async fn copy_track_link(&mut self, track_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let amp = Arc::clone(amp);
            let sf = self.storefront.clone();
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                let catalog_id = if !track_id.chars().all(|c| c.is_ascii_digit()) {
                    amp.resolve_catalog_song_id(&track_id)
                        .await
                        .unwrap_or(track_id)
                } else {
                    track_id
                };
                let url = format!("https://music.apple.com/{sf}/song/{catalog_id}");
                let _ = ui
                    .send(UiUpdate::CopyTextToClipboard {
                        text: url,
                        toast: "已复制 Apple Music 曲目链接".to_string(),
                    })
                    .await;
            });
        } else {
            let storefront = &self.storefront;
            let url = format!("https://music.apple.com/{storefront}/song/{track_id}");
            let _ = self
                .ui_tx
                .send(UiUpdate::CopyTextToClipboard {
                    text: url,
                    toast: "已复制曲目链接".to_string(),
                })
                .await;
        }
        #[cfg(not(feature = "online"))]
        {
            let _ = self
                .ui_tx
                .send(UiUpdate::CopyTextToClipboard {
                    text: track_id,
                    toast: "已复制曲目 ID".to_string(),
                })
                .await;
        }
    }

    pub(super) async fn copy_track_embed_code(&mut self, track_id: String) {
        #[cfg(feature = "online")]
        if let Some(amp) = self.amp_client.as_ref() {
            let amp = Arc::clone(amp);
            let sf = self.storefront.clone();
            let ui = self.ui_tx.clone();
            tokio::spawn(async move {
                match amp.resolve_catalog_song_id(&track_id).await {
                    Ok(catalog_id) if catalog_id.bytes().all(|byte| byte.is_ascii_digit()) => {
                        let url = format!("https://music.apple.com/{sf}/song/{catalog_id}");
                        let code = apple_music_embed_iframe(&url, true);
                        let _ = ui
                            .send(UiUpdate::CopyTextToClipboard {
                                text: code,
                                toast: am_core::tr("Copied Apple Music embed code").to_string(),
                            })
                            .await;
                    }
                    Ok(_) => {
                        let _ = ui
                            .send(UiUpdate::Toast(
                                am_core::tr("No public Apple Music link available").to_string(),
                            ))
                            .await;
                    }
                    Err(error) => {
                        let _ = ui.send(UiUpdate::Toast(error.user_toast_message())).await;
                    }
                }
            });
        }
        #[cfg(not(feature = "online"))]
        let _ = track_id;
    }

    pub(super) async fn view_track_credits(&mut self, track_id: String) {
        let track = self.search_song_cache.get(&track_id).or_else(|| {
            self.queue_engine
                .queue()
                .iter()
                .chain(self.queue_engine.history())
                .find(|track| track.id == track_id)
        });
        let basic = basic_track_credits(&track_id, track, &self.engine.controller().snapshot());
        #[cfg(feature = "online")]
        let pending = self
            .amp_client
            .as_ref()
            .filter(|_| {
                track_id.starts_with("i.")
                    || (!track_id.is_empty() && track_id.bytes().all(|b| b.is_ascii_digit()))
            })
            .map(|amp| {
                let amp = Arc::clone(amp);
                let sf = self.storefront.clone();
                let ui = self.ui_tx.clone();
                let credits = basic.clone();
                let store = self.cache_store.clone();
                let (tx, rx) = async_channel::bounded(2);
                tokio::spawn(async move {
                    tokio::select! {
                        _ = tx.closed() => {}
                        result = load_credits(&amp, &sf, &track_id, credits, store.as_ref(), &tx) => {
                            if let Err(e) = result && e.is_auth_expired() {
                                let _ = ui.send(UiUpdate::Toast(e.user_toast_message())).await;
                            }
                        }
                    }
                });
                rx
            });
        #[cfg(not(feature = "online"))]
        let pending = None;
        let _ = self
            .ui_tx
            .send(UiUpdate::ShowTrackCredits { basic, pending })
            .await;
    }

    pub(super) async fn set_sleep_timer(&mut self, mode: SleepTimerMode) {
        if let Some(h) = self.sleep_timer_task.take() {
            h.abort();
        }
        match mode {
            SleepTimerMode::Off => {
                self.sleep_after_current_track = false;
                let _ = self
                    .ui_tx
                    .send(UiUpdate::SleepTimerStatus { label: None })
                    .await;
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast("已关闭睡眠定时".to_string()))
                    .await;
            }
            SleepTimerMode::Minutes(mins) => {
                self.sleep_after_current_track = false;
                let fire_tx = self.sleep_fire_tx.clone();
                self.sleep_timer_task = Some(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(mins * 60)).await;
                    let _ = fire_tx.send(()).await;
                }));
                let label = format!("{mins} 分钟后暂停");
                let _ = self
                    .ui_tx
                    .send(UiUpdate::SleepTimerStatus {
                        label: Some(label.clone()),
                    })
                    .await;
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(format!("睡眠定时已设定：{label}")))
                    .await;
            }
            SleepTimerMode::EndOfTrack => {
                self.sleep_after_current_track = true;
                let label = "当前曲目播完后停止".to_string();
                let _ = self
                    .ui_tx
                    .send(UiUpdate::SleepTimerStatus {
                        label: Some(label.clone()),
                    })
                    .await;
                let _ = self
                    .ui_tx
                    .send(UiUpdate::Toast(format!("睡眠定时已设定：{label}")))
                    .await;
            }
        }
    }
}
