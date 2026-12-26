<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# 失敗することが分かっている GPU テスト

2026-12-25 に Intel Arc A770 で `app::tty::gpu_tests` の全件に加え、ガラス、ミラー、閉じるアニメーション、カーソル、デバイスのテストを実行した。全 524 件中 15 件が失敗した。このうち以下の 14 件は、2026-12-24 の機能を追加する前の `bf53e7a1` でも失敗した。修正したテストは一覧から削除する。

## 最初のフレームの次に、もう 1 枚のフレームが並ぶ

テストでは、最初のフレームの後に保留中のフリップがないと仮定して記録を比較する。実際にはもう 1 枚がキューに入ることがある。

電源とスリープ復帰のテストは、`first_frame_alone` で最初のフレームだけの状態にしてから始めるように修正した。次の 8 件も同じ方法で修正できる見込みだ。

`app::tty::gpu_tests` の 7 件:

- `a_failed_activation_is_retried_then_ends_the_session`
- `a_failed_resume_ends_the_session_with_exit_code_1`
- `a_second_activation_while_active_changes_nothing`
- `a_vt_round_trip_is_asked_after_the_delay_rearmed_on_resume_and_stops_after_the_third`
- `an_activation_while_a_retry_is_due_resets_the_device`
- `an_activation_whose_hdr_state_kms_refuses_is_retried_with_sdr`
- `without_debug_flags_an_idle_output_draws_nothing_more`

`app::tty::gpu_tests::state_tables` の 1 件:

- `a_hotplug_of_another_head_changes_nothing_of_this_heads_overlay_and_cursor_planes`

## 原因が分かっていないもの

| テスト | 症状 |
|---|---|
| `device_lost::a_live_cursor_in_motion_goes_on_across_a_loss` | 作り直したデバイスの最初のフレームで、波紋を塗りつぶす色が合わない。10 秒でタイムアウトすることもある |
| `device_lost::color::ten_losses_with_color_windows_on_the_screens` | デバイスロスト後に集計すると、取り付けた DMA-BUF が 2 枚解放されずに残る。何回目で失敗するかは一定しない |
| `device_lost::color::a_loss_at_each_failure_stage_with_color_windows_on_the_screens` | 同上 |
| `window_layers::bent::glass_gpu_tests::a_bent_windows_subsurface_at_a_negative_half_pixel_lies_in_its_glass_hole_on_the_gpu` | 前提とするウィンドウツリーの原点が、x = 104 ではなく 63 になる |
| `windows::closing::gpu_tests::a_rounded_windows_ghost_keeps_its_corners_on_the_gpu` | 閉じる途中の角の色が期待値と合わない |
| `windows::closing::gpu_tests::a_refused_rounded_ghosts_surfaces_keep_their_corners_on_the_gpu` | テスト終了時に GPU オブジェクトが残っている |

## 負荷が高いと失敗することがあるもの

- `power::kokectl_powers_the_heads_off_and_on` — 最初のフレームに続くフリップを待つため、消灯が遅れる。
- `toggles_switch_the_color_and_a_refused_first_frame_rolls_back` — 実時間 600 ms 以内に 2 回の切り替えが完了することを前提にしている。
- `effects::glass_gpu_tests::a_glass_past_the_area_keeps_its_blur_and_is_refreshed_through_the_app` — GPU が使用中だと失敗する。同じ GPU でゲームが動いているときに 1 回失敗し、単独では 8 回とも成功した。
