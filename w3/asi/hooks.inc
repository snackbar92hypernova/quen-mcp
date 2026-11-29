// The witcher3.exe functions W3Quen.asi hooks in a tracy launch (trace.h; nothing is hooked otherwise), ported from the
// W3Trace ASI's list without its three GPU-marker hooks. RVAs and bytes are 5.02's, Steam build 26940956 (PE stamp
// 0x6B070671; quen-w3 0.1.19: Steam build 26238013's, 0x6ADFBD7A; 0.1.18 and earlier: 5.01's, 0x6AC555A3).
// W3_HOOK(name, RVA, its 16 entry bytes, signature, kind)
//   signature I: 8 integer/pointer slots; F1: slot 1 is a float (XMM1), forwarded as a double so all 64 bits pass
//   kind: plain (a zone), custom (a wrapper written by hand in trace.h), probe (a zone, and <name>_probe in trace.h
//   before and after the call), count (no zone: a register-transparent thunk counts calls, plotted per render frame)
// Each line cites the KB (witcher3-mods re\, the tables of 5.02): its names.tsv row, and the hooks.tsv row of
// any other mod that changes the same site, which a tracy launch parks (crates/quen/src/profile.rs reads hooks.tsv for
// that). quen reads this file too.
// W3_CALL(name, RVA, its 16 entry bytes): a function W3Quen.asi calls and never changes (from quen-w3 0.1.13), its bytes
// checked against the running exe before each call. An includer defines the macro it wants; the other one is empty.
#ifndef W3_HOOK
#define W3_HOOK(NAME, RVA, BYTES, SIG, KIND)
#define W3_HOOK_EMPTY
#endif
#ifndef W3_CALL
#define W3_CALL(NAME, RVA, BYTES)
#define W3_CALL_EMPTY
#endif
W3_CALL(RemoteConsole_RunCommand, 0x24ED0F0, "\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x48\x89\x7c\x24\x18\x4c")  // names.tsv 0x24ED0F0 RemoteConsole run command; gates.tsv quen 0x24DBA50 -> 0x24ED0F0
W3_HOOK(CBaseEngine_Tick, 0x225F160, "\x40\x55\x53\x56\x57\x41\x56\x41\x57\x48\x8b\xec\x48\x83\xec\x58", F1, custom)  // names.tsv 0x225F160 CBaseEngine_Tick
W3_HOOK(CGame_Tick, 0x2288DA0, "\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x48\x89\x7c\x24\x18\x55", F1, plain)  // names.tsv 0x2288DA0 CGame_Tick
W3_HOOK(RenderThread_ProcessCommands, 0x1C74010, "\x48\x89\x5c\x24\x18\x55\x56\x57\x41\x56\x41\x57\x48\x83\xec\x20", I, plain)  // names.tsv 0x1C74010 RenderThread_ProcessCommands
W3_HOOK(CRenderFence_Signal, 0x1CB5BA0, "\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8b\xd9\x48\x83\xc1", I, plain)  // names.tsv 0x1CB5BA0 CRenderFence_Signal
W3_HOOK(Renderer_RenderScene, 0x1C22AD0, "\x48\x8b\xc4\x48\x89\x50\x10\x55\x53\x56\x41\x54\x41\x55\x41\x56", I, plain)  // names.tsv 0x1C22AD0 Renderer_RenderScene
W3_HOOK(Render_FrameTaskGraph, 0x1D3E4D0, "\x48\x8b\xc4\x4c\x89\x48\x20\x4c\x89\x40\x18\x48\x89\x50\x10\x55", I, plain)  // names.tsv 0x1D3E4D0 Render_FrameTaskGraph
W3_HOOK(Render_EndOfFrameSubmit, 0x1D05ED0, "\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x48\x89\x7c\x24\x18\x55", I, plain)  // names.tsv 0x1D05ED0 Render_EndOfFrameSubmit
W3_HOOK(RenderCmd_EndFrame_Exec, 0x1C2F960, "\x48\x89\x5c\x24\x18\x48\x89\x7c\x24\x20\x41\x56\x48\x83\xec\x20", I, custom)  // names.tsv 0x1C2F960 RenderCmd_EndFrame_Exec
W3_HOOK(RenderNormalTaskBatch_Run, 0x1D6BE30, "\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x57", I, plain)  // names.tsv 0x1D6BE30 RenderNormalTaskBatch_Run
W3_HOOK(RenderNormalEpilogueTaskBatch_Run, 0x1D6AFA0, "\x48\x8b\xc4\x48\x89\x58\x20\x55\x56\x57\x41\x54\x41\x55\x41\x56", I, plain)  // names.tsv 0x1D6AFA0 RenderNormalEpilogueTaskBatch_Run
W3_HOOK(RenderFinal2DTaskBatch_Run, 0x1D6CCD0, "\x48\x8b\xc4\x53\x57\x48\x81\xec\xe8\x00\x00\x00\x48\x89\x70\xe8", I, plain)  // names.tsv 0x1D6CCD0 RenderFinal2DTaskBatch_Run
W3_HOOK(RenderEarlyParticleTaskBatch_Run, 0x1D6BB00, "\x48\x8b\xc4\x48\x89\x58\x08\x48\x89\x70\x10\x48\x89\x78\x18\x55", I, plain)  // names.tsv 0x1D6BB00 RenderEarlyParticleTaskBatch_Run
W3_HOOK(SceneCullingTask_RunStages, 0x1C02050, "\x48\x89\x5c\x24\x10\x57\x48\x83\xec\x30\x8b\x41\x40\x8b\xfa\x48", I, plain)  // names.tsv 0x1C02050 SceneCullingTask_RunStages
W3_HOOK(SceneCulling_OcclusionStage, 0x1C045A0, "\x40\x55\x53\x57\x41\x55\x48\x8d\xac\x24\x68\x67\xfe\xff\xb8\x98", I, plain)  // names.tsv 0x1C045A0 SceneCulling_OcclusionStage
W3_HOOK(MeshBatcher_RenderMeshes, 0x1C8A060, "\x4c\x89\x44\x24\x18\x48\x89\x54\x24\x10\x55\x57\x41\x54\x41\x56", I, plain)  // names.tsv 0x1C8A060 MeshBatcher_RenderMeshes
W3_HOOK(ShadowCulling_Parallel, 0x1CFB890, "\x4c\x89\x4c\x24\x20\x4c\x89\x44\x24\x18\x48\x89\x54\x24\x10\x48", I, plain)  // names.tsv 0x1CFB890 ShadowCulling_Parallel
W3_HOOK(CRenderFence_Wait, 0x1CB5BF0, "\x40\x53\x48\x83\xec\x60\x48\x8b\xd9\xba\x64\x00\x00\x00\x48\x8b", I, plain)  // names.tsv 0x1CB5BF0 CRenderFence_Wait
W3_HOOK(RenderRing_Alloc, 0x23375F0, "\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x48", I, custom)  // names.tsv 0x23375F0 RenderRing_Alloc
W3_HOOK(JobCounter_Wait, 0x1D5F610, "\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x30\x48\x8d\x44\x24\x20\x48", I, custom)  // names.tsv 0x1D5F610 JobCounter_Wait
W3_HOOK(RenderDispatcher_JobPop, 0x1D5F720, "\x48\x89\x5c\x24\x10\x57\x48\x83\xec\x30\x48\x8b\xfa\x48\xc7\x44", I, custom)  // names.tsv 0x1D5F720 RenderDispatcher_JobPop
W3_HOOK(RTAS_WaitCollectAndPrebuild, 0x1F1D200, "\x48\x89\x5c\x24\x18\x48\x89\x74\x24\x20\x55\x57\x41\x54\x48\x8b", I, plain)  // names.tsv 0x1F1D200 RTAS_WaitCollectAndPrebuild
W3_HOOK(RenderRaytracingDataTaskBatch_Run, 0x1D6AB80, "\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x48", I, plain)  // names.tsv 0x1D6AB80 RenderRaytracingDataTaskBatch_Run
W3_HOOK(RenderRaytracingDispatchTaskBatch_Run, 0x1D6D070, "\x40\x53\x48\x83\xec\x20\x48\x8b\xd9\x48\x8b\x49\x28\x48\x83\xc1", I, plain)  // names.tsv 0x1D6D070 RenderRaytracingDispatchTaskBatch_Run
W3_HOOK(RenderRaytracingDataEpilogueTaskBatch_Run, 0x1D6C980, "\x40\x55\x48\x83\xec\x40\x48\x89\x74\x24\x60\x48\x89\x7c\x24\x38", I, plain)  // names.tsv 0x1D6C980 RenderRaytracingDataEpilogueTaskBatch_Run
W3_HOOK(RT_UpdateRayTracingData, 0x1C2B550, "\x48\x8b\xc4\x48\x89\x50\x10\x48\x89\x48\x08\x53\x56\x57\x41\x54", I, plain)  // names.tsv 0x1C2B550 RT_UpdateRayTracingData; hooks.tsv 0x1C2B550 hook W3EngineTweaks 1.12.4 (RT split consumer)
W3_HOOK(DxRT_CollectTlasAndShaderTable, 0x1EFA5A0, "\x48\x89\x5c\x24\x10\x48\x89\x6c\x24\x18\x48\x89\x74\x24\x20\x57", I, plain)  // names.tsv 0x1EFA5A0 DxRT_CollectTlasAndShaderTable
W3_HOOK(RT_CollectTlasTask_Run, 0x1F1A5D0, "\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x57", I, plain)  // names.tsv 0x1F1A5D0 RT_CollectTlasTask_Run
W3_HOOK(RT_TlasEmplaceBatch_Run, 0x05106F0, "\x48\x89\x5c\x24\x10\x48\x89\x6c\x24\x18\x48\x89\x74\x24\x20\x57", I, plain)  // names.tsv 0x5106F0 RT_TlasEmplaceBatch_Run
W3_HOOK(RTAS_RecordBuilds, 0x1F1CB00, "\x48\x89\x5c\x24\x20\x48\x89\x4c\x24\x08\x55\x56\x57\x41\x54\x41", I, plain)  // names.tsv 0x1F1CB00 RTAS_RecordBuilds
W3_HOOK(PT_MainPass, 0x1C26D00, "\x48\x89\x54\x24\x10\x55\x53\x56\x57\x41\x54\x41\x56\x41\x57\x48", I, plain)  // names.tsv 0x1C26D00 PT_MainPass
W3_HOOK(HairWorks_BuildOrUpdateBLASes, 0x2833880, "\x40\x53\x55\x41\x54\x41\x57\x48\x83\xec\x38\x48\x8b\xe9\x4c\x8b", I, plain)  // names.tsv 0x2833880 HairWorks_BuildOrUpdateBLASes
W3_HOOK(RTCull_RunStages, 0x1C01860, "\x40\x53\x48\x83\xec\x30\x8b\x41\x40\x48\x8b\xd9\x83\xf8\x03\x0f", I, plain)  // names.tsv 0x1C01860 RTCull_RunStages
W3_HOOK(RTCull_ProximityWalk, 0x1CFE590, "\x48\x8b\xc4\x48\x89\x58\x08\x48\x89\x70\x10\x48\x89\x78\x18\x4c", I, probe)  // names.tsv 0x1CFE590 RTCull_ProximityWalk
W3_HOOK(RTQueue_PushReady, 0x1CE0BF0, "\x41\x54\x41\x55\x41\x56\x41\x57\x48\x8b\x05\x59\x57\xdf\x03\x45", I, probe)  // names.tsv 0x1CE0BF0 RTQueue_PushReady
W3_HOOK(RTCull_Join, 0x1BFA060, "\x40\x53\x48\x83\xec\x20\x65\x48\x8b\x04\x25\x58\x00\x00\x00\x48", I, plain)  // names.tsv 0x1BFA060 RTCull_Join
W3_HOOK(RT_MeshListSubmit, 0x1BFD850, "\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x48", I, plain)  // names.tsv 0x1BFD850 RT_MeshListSubmit; hooks.tsv 0x1BFD850 hook W3EngineTweaks 1.12.4 (RT split per-batch mesh update)
W3_HOOK(RT_MeshBatcherMaterials, 0x1C8DD90, "\x4c\x8b\xdc\x4d\x89\x43\x18\x49\x89\x4b\x08\x55\x57\x41\x55\x49", I, plain)  // names.tsv 0x1C8DD90 RT_MeshBatcherMaterials
W3_HOOK(RT_TerrainMaterialSync, 0x1D33300, "\x40\x55\x53\x57\x41\x55\x41\x57\x48\x8d\x6c\x24\xc9\x48\x81\xec", I, plain)  // names.tsv 0x1D33300 RT_TerrainMaterialSync
W3_HOOK(SpeedTree_RenderProxy, 0x1CF0DF0, "\x48\x89\x54\x24\x10\x55\x56\x57\x41\x55\x41\x56\x48\x8d\xac\x24", I, plain)  // names.tsv 0x1CF0DF0 SpeedTree_RenderProxy
W3_HOOK(ScenePass_Render, 0x1C31060, "\x48\x89\x4c\x24\x08\x55\x53\x41\x54\x48\x8d\xac\x24\x00\xef\xff", I, plain)  // names.tsv 0x1C31060 ScenePass_Render
W3_HOOK(Lighting_Render, 0x1C41270, "\x48\x89\x4c\x24\x08\x55\x56\x57\x41\x54\x41\x56\x41\x57\x48\x8d", I, plain)  // names.tsv 0x1C41270 Lighting_Render
W3_HOOK(Lighting_ShadowMask, 0x1C771C0, "\x48\x8b\xc4\x4c\x89\x48\x20\x4c\x89\x40\x18\x48\x89\x50\x10\x48", I, plain)  // names.tsv 0x1C771C0 Lighting_ShadowMask
W3_HOOK(Lighting_AO, 0x1C1D360, "\x44\x89\x4c\x24\x20\x53\x56\x57\x48\x81\xec\xf0\x00\x00\x00\x48", I, plain)  // names.tsv 0x1C1D360 Lighting_AO
W3_HOOK(Lighting_RTLights, 0x1C261A0, "\x48\x89\x54\x24\x10\x55\x56\x41\x56\x48\x8d\xac\x24\xe0\xf2\xff", I, plain)  // names.tsv 0x1C261A0 Lighting_RTLights
W3_HOOK(Lighting_TiledDeferred, 0x1C77D90, "\x48\x8b\xc4\x44\x89\x40\x18\x55\x53\x56\x57\x41\x54\x41\x55\x41", I, plain)  // names.tsv 0x1C77D90 Lighting_TiledDeferred
W3_HOOK(Lighting_SSS, 0x1C79DB0, "\x48\x8b\xc4\x48\x89\x58\x10\x48\x89\x70\x18\x44\x89\x48\x20\x55", I, plain)  // names.tsv 0x1C79DB0 Lighting_SSS
W3_HOOK(Lighting_HBIL, 0x1C36700, "\x48\x89\x5c\x24\x10\x48\x89\x74\x24\x18\x55\x57\x41\x54\x41\x55", I, plain)  // names.tsv 0x1C36700 Lighting_HBIL
W3_HOOK(Denoiser_PackSignals, 0x1C3A680, "\x48\x8b\xc4\x48\x89\x48\x08\x55\x53\x56\x57\x41\x54\x41\x55\x41", I, plain)  // names.tsv 0x1C3A680 Denoiser_PackSignals
W3_HOOK(PT_TracePass, 0x1C27CF0, "\x48\x89\x5c\x24\x18\x48\x89\x74\x24\x20\x55\x57\x41\x54\x41\x56", I, plain)  // names.tsv 0x1C27CF0 PT_TracePass
W3_HOOK(PT_GIComposite, 0x1C2A080, "\x48\x8b\xc4\x44\x88\x48\x20\x4c\x89\x40\x18\x55\x53\x56\x57\x41", I, plain)  // names.tsv 0x1C2A080 PT_GIComposite
W3_HOOK(SSR_Render, 0x1C3ECE0, "\x48\x89\x4c\x24\x08\x57\x41\x54\x41\x56\x41\x57\x48\x81\xec\xb8", I, plain)  // names.tsv 0x1C3ECE0 SSR_Render
W3_HOOK(PostChain_Render, 0x1C17050, "\x4c\x89\x4c\x24\x20\x48\x89\x54\x24\x10\x48\x89\x4c\x24\x08\x55", I, plain)  // names.tsv 0x1C17050 PostChain_Render
W3_HOOK(Post_Exposure, 0x1C1C900, "\x48\x8b\xc4\x44\x89\x48\x20\x55\x53\x41\x57\x48\x8d\xa8\xa8\xfd", I, plain)  // names.tsv 0x1C1C900 Post_Exposure
W3_HOOK(Post_Upscaler, 0x1C11AD0, "\x48\x8b\xc4\x44\x89\x40\x18\x55\x53\x56\x57\x41\x54\x41\x56\x41", I, plain)  // names.tsv 0x1C11AD0 Post_Upscaler
W3_HOOK(Post_Bloom, 0x1C148B0, "\x40\x55\x56\x48\x8d\xac\x24\x58\xf7\xff\xff\x48\x81\xec\xa8\x09", I, plain)  // names.tsv 0x1C148B0 Post_Bloom
W3_HOOK(Post_Tonemap, 0x034C370, "\x48\x8b\xc4\x44\x88\x48\x20\x48\x89\x50\x10\x48\x89\x48\x08\x55", I, plain)  // names.tsv 0x34C370 Post_Tonemap
W3_HOOK(Post_FinalGrade, 0x1C14680, "\x48\x89\x5c\x24\x10\x48\x89\x6c\x24\x18\x48\x89\x74\x24\x20\x57", I, plain)  // names.tsv 0x1C14680 Post_FinalGrade
W3_HOOK(GBuffer_Fill, 0x1D2AF50, "\x48\x89\x4c\x24\x08\x55\x53\x56\x57\x41\x54\x41\x55\x41\x56\x41", I, plain)  // names.tsv 0x1D2AF50 GBuffer_Fill
W3_HOOK(LocalLightShadows, 0x1C3E5A0, "\x40\x53\x56\x48\x83\xec\x38\x48\x8b\x42\x10\x48\x8b\xda\x48\x8b", I, plain)  // names.tsv 0x1C3E5A0 LocalLightShadows; hooks.tsv 0x1C3E5A0 hook W3EngineTweaks 1.12.4 (local-shadow offload)
W3_HOOK(DepthPrepass, 0x1C3E140, "\x48\x8b\xc4\x41\x55\x41\x57\x48\x83\xec\x68\x4c\x8b\x7a\x10\x48", I, plain)  // names.tsv 0x1C3E140 DepthPrepass
W3_HOOK(RT_ShadowsPass, 0x1C25DD0, "\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x48\x89\x7c\x24\x18\x4c", I, plain)  // names.tsv 0x1C25DD0 RT_ShadowsPass
W3_HOOK(PT_HairPass, 0x1C28490, "\x40\x55\x56\x41\x56\x41\x57\x48\x8d\xac\x24\x68\xf2\xff\xff\x48", I, plain)  // names.tsv 0x1C28490 PT_HairPass
W3_HOOK(PT_LightList, 0x1C28ED0, "\x44\x88\x44\x24\x18\x48\x89\x4c\x24\x08\x53\x55\x56\x57\x41\x54", I, probe)  // names.tsv 0x1C28ED0 PT_LightList
W3_HOOK(PT_LightSort, 0x0351BA0, "\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x60\x8b", I, probe)  // names.tsv 0x351BA0 PT_LightSort; hooks.tsv 0x351BA0 hook W3LightCache 1.1 (PT light sort)
W3_HOOK(PT_LightSortLoop, 0x1C22620, "\x40\x57\x41\x56\x41\x57\x48\x83\xec\x60\x4d\x63\xd8\x45\x8b\xf9", I, custom)  // names.tsv 0x1C22620 PT_LightSortLoop
W3_HOOK(LightBlock_Upload, 0x1C7CA50, "\x40\x53\x48\x83\xec\x30\x48\x8b\x81\xb0\x06\x00\x00\x48\x8b\xd9", I, probe)  // names.tsv 0x1C7CA50 LightBlock_Upload
W3_HOOK(Submit_Phase, 0x03885A0, "\x48\x89\x4c\x24\x08\x53\x56\x41\x56\x48\x83\xec\x60\x83\x79\x40", I, probe)  // names.tsv 0x3885A0 Submit_Phase
W3_HOOK(Submit_Fixups, 0x0509AA0, "\x40\x53\x55\x41\x57\x48\x83\xec\x40\x48\x8b\x1a\x4c\x8b\xf9\x48", I, probe)  // names.tsv 0x509AA0 Submit_Fixups
W3_HOOK(Submit_Execute, 0x050A060, "\x48\x8b\xc4\x48\x89\x50\x10\x55\x53\x56\x57\x41\x56\x48\x8d\x68", I, plain)  // names.tsv 0x50A060 Submit_Execute
W3_HOOK(GpuCtx_Close, 0x1F02690, "\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8d\xb9\xc0\x04\x21", I, probe)  // names.tsv 0x1F02690 GpuCtx_Close
W3_HOOK(RTSBT_Build, 0x1F30AB0, "\x48\x89\x4c\x24\x08\x55\x53\x56\x57\x41\x54\x41\x55\x48\x8d\x6c", I, probe)  // names.tsv 0x1F30AB0 RTSBT_Build
W3_HOOK(RTMat_SlotPush, 0x1F2F890, "\x40\x57\x48\x83\xec\x50\x8b\xc2\x41\x8b\xf9\x4c\x8b\xc9\x48\x8d", I, count)  // names.tsv 0x1F2F890 RTMat_SlotPush
W3_HOOK(RTSkin_ChunkDispatch, 0x1D1D440, "\x44\x88\x4c\x24\x20\x44\x89\x44\x24\x18\x55\x57\x41\x55\x41\x57", I, count)  // names.tsv 0x1D1D440 RTSkin_ChunkDispatch
W3_HOOK(RTCollect_MeshProxy, 0x1D36630, "\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x30\xf6\x81\x20\x01\x00\x00", I, count)  // names.tsv 0x1D36630 RTCollect_MeshProxy
W3_HOOK(Barrier_Add, 0x1EEB260, "\x40\x53\x41\x56\x48\x83\xec\x38\x83\x3a\x00\x48\x8b\xda\x4c\x8b", I, count)  // names.tsv 0x1EEB260 Barrier_Add
#ifdef W3_HOOK_EMPTY
#undef W3_HOOK
#undef W3_HOOK_EMPTY
#endif
#ifdef W3_CALL_EMPTY
#undef W3_CALL
#undef W3_CALL_EMPTY
#endif
