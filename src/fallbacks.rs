//! Bounded session history. A state is latched once, events count affected
//! frames or operations. No allocation or formatting on the render path.
use crate::{gpu::ReflexState, i18n::Language, settings::DisplaySync, statistics::Snapshot};

macro_rules! reasons {
    ($($id:ident => [$($text:literal),+]),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Reason { $($id),+ }
        impl Reason {
            const ALL: &'static [Self] = &[$(Self::$id),+];
            pub fn label(self, lang: Language) -> &'static str {
                // Same column order as the main catalog. Keep every translation
                // mandatory without allocating strings on the render thread.
                let labels: [&'static str; Language::ALL.len()] = match self {
                    $(Self::$id => [$($text),+]),+
                };
                labels[lang as usize]
            }
        }
    }
}
reasons! {
    Shortfall => ["Sustained Frame Rate Shortfall", "持续未达到补帧目标", "持續未達補幀目標", "FPS por debajo del Objetivo", "Cadence Cible non Atteinte", "目標フレームレート未達が継続", "Ziel-FPS Dauerhaft Verfehlt", "목표 프레임률 지속 미달", "FPS abaixo da Meta", "FPS sotto l’Obiettivo"],
    Refresh => ["Target above Refresh Rate", "目标帧率超过刷新率", "目標幀率超過更新率", "Objetivo Superior al Refresco", "Cible au-delà du Rafraîchissement", "目標 FPS がリフレッシュレートを超過", "Ziel-FPS über Bildwiederholrate", "목표 FPS가 주사율을 초과함", "Meta acima da Taxa de Atualização", "FPS oltre la Frequenza del Display"],
    Uneven => ["Uneven Display Cadence", "帧间隔不均匀", "影格間隔不均勻", "Intervalos de Imagen Irregulares", "Cadence d’Affichage Irrégulière", "表示間隔が不均一", "Ungleichmäßige Bildabstände", "표시 간격 불균일", "Intervalos de Exibição Irregulares", "Cadenza di Visualizzazione Irregolare"],
    FileCost => ["VFG Exceeds Playback Budget", "视频补帧耗时超出预算", "影片補幀耗時超出預算", "VFG Tarda Demasiado en el Video", "VFG Trop Lent pour la Vidéo", "動画の VFG 処理時間超過", "VFG für Video zu Langsam", "동영상 VFG 처리 시간 초과", "VFG Lento Demais para o Vídeo", "VFG Troppo Lento per il Video"],
    PairCost => ["Limited Time for Generation", "补帧时间不足", "補幀時間不足", "Poco Tiempo para Generar Cuadros", "Temps de Génération Limité", "フレーム生成の時間不足", "Wenig Zeit zur Frame-Erzeugung", "프레임 생성 시간 부족", "Pouco Tempo para Gerar Quadros", "Poco Tempo per Generare Fotogrammi"],
    Late => ["Expired Interpolation", "补帧超时，保留原帧", "補幀逾時，保留原幀", "Interpolación fuera de Plazo", "Interpolation hors Délai", "補間フレームが時間切れ", "Zwischenbild zu Spät", "보간 프레임 시간 초과", "Interpolação fora do Prazo", "Interpolazione in Ritardo"],
    FileLate => ["Late Video Interpolation", "视频补帧超时", "影片補幀逾時", "Interpolación de Video Tardía", "Interpolation Vidéo en Retard", "動画の補間フレームが遅延", "Video-Zwischenbild zu Spät", "동영상 보간 지연", "Interpolação de Vídeo Atrasada", "Interpolazione Video in Ritardo"],
    FileReset => ["File Queue Reset", "文件队列积压重置", "檔案佇列積壓重設", "Cola de Video Reiniciada", "File Vidéo Réinitialisée", "動画キューをリセット", "Videopuffer Zurückgesetzt", "동영상 대기열 초기화", "Fila de Vídeo Reiniciada", "Coda Video Reimpostata"],
    BusyGeneration => ["VFG Resource Wait", "VFG 等待空闲资源", "VFG 等待可用資源", "Espera de Recursos de VFG", "Attente de Ressources VFG", "VFG のリソース待ち", "Warten auf VFG-Ressourcen", "VFG 리소스 대기", "Espera por Recursos do VFG", "Attesa Risorse VFG"],
    BusyDisplay => ["Display Queue Backpressure", "显示队列阻塞", "顯示佇列阻塞", "Cola de Pantalla Saturada", "File d’Affichage Saturée", "表示キューが満杯", "Anzeigewarteschlange Voll", "표시 대기열 포화", "Fila de Exibição Cheia", "Coda di Visualizzazione Piena"],
    Queue => ["Pending Output Replaced", "待输出帧被替换", "待輸出幀被取代", "Salida Pendiente Sustituida", "Image en Attente Remplacée", "出力待ちフレームを置換", "Ausgabebild Ersetzt", "출력 대기 프레임 교체", "Saída Pendente Substituída", "Fotogramma in Attesa Sostituito"],
    Capture => ["Pending Input Replaced", "待处理的输入帧被替换", "待處理的輸入影格被取代", "Entrada Pendiente Sustituida", "Image d’Entrée Remplacée", "未処理の入力を置換", "Eingangsbild Ersetzt", "처리 전 입력 교체", "Entrada Pendente Substituída", "Ingresso in Attesa Sostituito"],
    Upload => ["Upload Slots Busy", "上传槽忙，跳过输入", "上傳槽忙，跳過輸入", "Búferes de Carga Ocupados", "Tampons de Transfert Occupés", "転送バッファー使用中", "Upload-Puffer Belegt", "업로드 버퍼 사용 중", "Buffers de Envio Ocupados", "Buffer di Caricamento Occupati"],
    XessLimit => ["Intel XeSS-FG Target Unsupported", "Intel XeSS-FG 不支持所选倍率", "Intel XeSS-FG 不支援所選倍率", "Multiplicador Intel XeSS-FG no Admitido", "Multiplicateur Intel XeSS-FG non Pris en Charge", "Intel XeSS-FG 非対応の倍率", "Intel XeSS-FG-Faktor nicht Unterstützt", "Intel XeSS-FG 배율 미지원", "Multiplicador Intel XeSS-FG Incompatível", "Moltiplicatore Intel XeSS-FG non Supportato"],
    XessShort => ["Intel XeSS-FG Missed Output", "Intel XeSS-FG 未交付全部补帧", "Intel XeSS-FG 未交付全部補幀", "Faltan Fotogramas de Intel XeSS-FG", "Images Intel XeSS-FG Manquantes", "Intel XeSS-FG の出力フレーム不足", "Intel XeSS-FG-Bilder Fehlen", "Intel XeSS-FG 출력 프레임 부족", "Quadros Ausentes no Intel XeSS-FG", "Fotogrammi Intel XeSS-FG Mancanti"],
    XessMotion => ["Intel XeSS-FG Motion Unavailable", "Intel XeSS-FG 运动输入不可用", "Intel XeSS-FG 動態輸入無法使用", "Sin Vectores para Intel XeSS-FG", "Vecteurs Intel XeSS-FG Indisponibles", "Intel XeSS-FG の動きベクトルなし", "Intel XeSS-FG ohne Bewegungsvektoren", "Intel XeSS-FG 모션 벡터 없음", "Sem Vetores para Intel XeSS-FG", "Vettori Intel XeSS-FG non Disponibili"],
    FlowLate => ["Optical Flow Timeout", "光流搜索超时", "光流搜尋逾時", "Tiempo de Flujo Óptico Agotado", "Délai du Flux Optique Dépassé", "オプティカルフローが時間切れ", "Zeitüberschreitung beim Optischen Fluss", "옵티컬 플로 시간 초과", "Tempo do Fluxo Óptico Esgotado", "Timeout del Flusso Ottico"],
    FlowReset => ["Motion History Reset", "运动矢量历史已重置", "運動向量歷史已重設", "Historial de Movimiento Reiniciado", "Historique des Mouvements Réinitialisé", "動きベクトルの履歴をリセット", "Bewegungsverlauf Zurückgesetzt", "모션 기록 초기화", "Histórico de Movimento Reiniciado", "Cronologia del Movimento Azzerata"],
    Xell => ["Input Replaced after XeLL", "XeLL 等待后换帧", "XeLL 等待後換幀", "Entrada Sustituida tras XeLL", "Entrée Remplacée après XeLL", "XeLL 待機後に入力を置換", "Eingang nach XeLL Ersetzt", "XeLL 대기 후 입력 교체", "Entrada Trocada após XeLL", "Ingresso Sostituito dopo XeLL"],
    Vrr => ["VRR unavailable", "VRR 不可用", "VRR 無法使用", "VRR no disponible", "VRR indisponible", "VRR 利用不可", "VRR nicht verfügbar", "VRR 사용 불가", "VRR indisponível", "VRR non disponibile"],
    SourceClock => ["Display Clock → Source Clock", "显示时钟 → 输入时钟", "顯示時脈 → 輸入時脈", "Reloj de Pantalla → Fuente", "Horloge d’Écran → Source", "表示クロック → 入力クロック", "Anzeigetakt → Quelltakt", "화면 → 소스 클록", "Relógio da Tela → Fonte", "Clock dello Schermo → Sorgente"],
    Feedback => ["DXGI Feedback Overrun", "显示回执溢出", "顯示回報溢位", "Desbordamiento de Datos DXGI", "Saturation des Retours DXGI", "DXGI の表示通知があふれました", "DXGI-Rückmeldungen Übergelaufen", "DXGI 피드백 버퍼 초과", "Buffer de Dados DXGI Cheio", "Buffer di Riscontro DXGI Pieno"],
    MissedRefresh => ["Missed Refresh Slot", "错过锁定的刷新时刻", "錯過鎖定的更新時刻", "Refresco Perdido", "Rafraîchissement Manqué", "表示タイミングを逸失", "Bildwechsel Verpasst", "새로 고침 시점 놓침", "Ciclo de Atualização Perdido", "Aggiornamento Mancato"],
    Grid => ["Display Lock Unavailable", "无法锁定刷新时刻", "無法鎖定更新時刻", "Bloqueo de Refresco no Disponible", "Verrouillage d’Affichage Indisponible", "表示タイミングを固定できません", "Bildtaktbindung nicht Verfügbar", "표시 시점 고정 불가", "Bloqueio de Exibição Indisponível", "Blocco sul Refresh non Disponibile"],
    Lock => ["Display Lock Released", "显示锁定失效", "顯示鎖定失效", "Bloqueo de Refresco Desactivado", "Verrouillage d’Affichage Désactivé", "表示タイミングの固定を解除", "Bildtaktbindung Aufgehoben", "표시 시점 고정 해제", "Bloqueio de Exibição Desativado", "Blocco sul Refresh Disattivato"],
    Suspend => ["Display Lock Suspended", "暂停显示锁定", "暫停顯示鎖定", "Bloqueo de Refresco en Pausa", "Verrouillage d’Affichage en Pause", "表示タイミングの固定を一時停止", "Bildtaktbindung Pausiert", "표시 시점 고정 일시 중지", "Bloqueio de Exibição Suspenso", "Blocco sul Refresh Sospeso"],
    Clock => ["Unknown Refresh → 60 Hz", "未知刷新率 → 60 Hz", "未知更新率 → 60 Hz", "Frecuencia Desconocida → 60 Hz", "Fréquence Inconnue → 60 Hz", "更新頻度不明 → 60 Hz", "Bildwiederholrate Unbekannt → 60 Hz", "주사율 알 수 없음 → 60 Hz", "Taxa Desconhecida → 60 Hz", "Frequenza Ignota → 60 Hz"],
    Backend => ["Frame Generation Unavailable", "补帧后端失效", "補幀後端失效", "Generación no Disponible", "Génération d’Images Indisponible", "フレーム生成を利用できません", "Frame-Generierung nicht Verfügbar", "프레임 생성 불가", "Geração de Quadros Indisponível", "Generazione Fotogrammi non Disponibile"],
    Index => ["Boost → Standard VFG", "Boost → 常规 VFG", "Boost → 一般 VFG", "Boost → VFG Estándar", "Boost → VFG Standard", "Boost → 標準 VFG", "Boost → Standard-VFG", "Boost → 표준 VFG", "Boost → VFG Padrão", "Boost → VFG Standard"],
    SpatialReuse => ["Boost Spatial Reuse Off", "Boost 空间复用失效", "Boost 空間重用失效", "Reutilización Espacial de Boost Desactivada", "Réutilisation Spatiale de Boost Désactivée", "Boost の空間再利用が無効", "Räumliche Boost-Wiederverwendung Aus", "Boost 공간 재사용 꺼짐", "Reuso Espacial do Boost Desativado", "Riutilizzo Spaziale Boost Disattivato"],
    Flow => ["Optical Flow Unavailable", "光流失效", "光流失效", "Flujo Óptico no Disponible", "Flux Optique Indisponible", "オプティカルフローを利用できません", "Optischer Fluss nicht Verfügbar", "옵티컬 플로 사용 불가", "Fluxo Óptico Indisponível", "Flusso Ottico non Disponibile"],
    FlowCost => ["NVOFA Cost Unavailable", "NVOFA 匹配代价不可用", "NVOFA 比對成本無法使用", "Costo de Coincidencia NVOFA no Disponible", "Coût de Correspondance NVOFA Indisponible", "NVOFA のマッチングコストなし", "NVOFA-Abgleichskosten Fehlen", "NVOFA 매칭 비용 정보 없음", "Custo de Correspondência NVOFA Indisponível", "Costo di Corrispondenza NVOFA non Disponibile"],
    FileRate => ["Unknown Rate → 30 FPS", "未知帧率 → 30 FPS", "未知幀率 → 30 FPS", "FPS Desconocidos → 30 FPS", "Cadence Inconnue → 30 FPS", "フレームレート不明 → 30 FPS", "Bildrate Unbekannt → 30 FPS", "프레임률 알 수 없음 → 30 FPS", "FPS Desconhecidos → 30 FPS", "Frame Rate Ignoto → 30 FPS"],
    Luma => ["Cut Detection Unavailable", "硬解切镜检测失效", "硬解轉場偵測失效", "Detección de Cortes no Disponible", "Détection des Coupes Indisponible", "シーン切り替え検出が無効", "Schnitterkennung nicht Verfügbar", "장면 전환 감지 불가", "Detecção de Cortes Indisponível", "Rilevamento Cambi Scena non Disponibile"],
    Decode => ["Software Decoding", "使用软件解码", "使用軟體解碼", "Decodificación por Software", "Décodage Logiciel", "ソフトウェアデコード", "Softwaredekodierung", "소프트웨어 디코딩", "Decodificação por Software", "Decodifica Software"],
    DecodeFailed => ["Hardware → Software", "硬解失败 → 软解", "硬解失敗 → 軟解", "Decodificación por Hardware → Software", "Décodage Matériel → Logiciel", "ハードウェア → ソフトウェアデコード", "Hardware- → Softwaredekodierung", "하드웨어 → 소프트웨어 디코딩", "Decodificação por Hardware → Software", "Decodifica Hardware → Software"],
    Corrupt => ["Decode Errors Skipped", "跳过解码坏帧", "跳過解碼壞幀", "Fotogramas Dañados Omitidos", "Images Corrompues Ignorées", "破損フレームをスキップ", "Defekte Bilder Übersprungen", "손상된 프레임 건너뜀", "Quadros Corrompidos Ignorados", "Fotogrammi Danneggiati Saltati"],
    Restart => ["Decoder Reset", "解码器重置", "解碼器重設", "Decodificador Reiniciado", "Décodeur Réinitialisé", "デコーダーをリセット", "Decoder Zurückgesetzt", "디코더 초기화", "Decodificador Reiniciado", "Decoder Reimpostato"],
    NrModel => ["NR Model Restored", "NR 恢复上一模型", "NR 恢復上一模型", "Modelo NR Anterior Restaurado", "Modèle NR Précédent Rétabli", "前の NR モデルに復帰", "Vorheriges NR-Modell Wiederhergestellt", "이전 NR 모델 복원", "Modelo NR Anterior Restaurado", "Modello NR Precedente Ripristinato"],
    NrEdition => ["NR Edition Changed or Unavailable", "NR 版本已切换或不可用", "NR 版本已切換或無法使用", "Edición de NR Cambiada o no Disponible", "Édition NR Modifiée ou Indisponible", "NR の版が変更または利用不可", "NR-Edition Geändert oder nicht Verfügbar", "NR 버전 변경 또는 사용 불가", "Edição NR Alterada ou Indisponível", "Edizione NR Cambiata o non Disponibile"],
    Nr => ["NR Unavailable", "NR 处理失败", "NR 處理失敗", "Error de Procesamiento NR", "Échec du Traitement NR", "NR 処理失敗", "NR-Verarbeitung Fehlgeschlagen", "NR 처리 실패", "Falha no Processamento NR", "Elaborazione NR Fallita"],
    NrMemory => ["NR Using Full Textures", "NR 改用完整纹理", "NR 改用完整紋理", "NR Usa Texturas Completas", "NR Utilise des Textures Complètes", "NR をフルテクスチャに切り替え", "NR Nutzt Vollständige Texturen", "NR 전체 텍스처 사용", "NR Usa Texturas Completas", "NR Usa Texture Complete"],
    VsrProbe => ["Checking RTX Video", "正在检测 RTX Video", "正在偵測 RTX Video", "RTX Video en Comprobación", "Vérification de RTX Video", "RTX Video を確認中", "RTX Video wird Geprüft", "RTX Video 확인 중", "Verificando RTX Video", "Verifica di RTX Video"],
    NativeHdr => ["HDR Pauses SDR Effects", "HDR 输入暂停 SDR 滤镜", "HDR 輸入暫停 SDR 濾鏡", "HDR Pausa los Efectos SDR", "Effets SDR Suspendus en HDR", "HDR 入力で SDR 効果を一時停止", "SDR-Effekte bei HDR Pausiert", "HDR 입력 시 SDR 효과 일시 중지", "HDR Pausa os Efeitos SDR", "Effetti SDR Sospesi in HDR"],
    NisScale => ["NIS Pre-Scaling", "NIS 超过 2× 先预缩放", "NIS 超過 2× 先預縮放", "Escalado Previo a NIS", "Redimensionnement avant NIS", "NIS の前に拡大", "Vorskalierung für NIS", "NIS 사전 크기 조정", "Pré-Dimensionamento para NIS", "Pre-Ridimensionamento NIS"],
    NguSize => ["NGU Bypass at Native Size", "未放大，跳过 NGU", "未放大，略過 NGU", "NGU Omitido a Tamaño Nativo", "NGU Ignoré à la Taille Native", "等倍では NGU をスキップ", "NGU bei Originalgröße Übersprungen", "원본 크기에서 NGU 건너뜀", "NGU Ignorado no Tamanho Nativo", "NGU Escluso a Dimensioni Native"],
    Vsr => ["RTX VSR Unavailable", "RTX VSR 不可用", "RTX VSR 無法使用", "RTX VSR no Disponible", "RTX VSR Indisponible", "RTX VSR を利用できません", "RTX VSR nicht Verfügbar", "RTX VSR 사용 불가", "RTX VSR Indisponível", "RTX VSR non Disponibile"],
    Hdr => ["RTX HDR Unavailable", "RTX HDR 不可用", "RTX HDR 無法使用", "RTX HDR no Disponible", "RTX HDR Indisponible", "RTX HDR を利用できません", "RTX HDR nicht Verfügbar", "RTX HDR 사용 불가", "RTX HDR Indisponível", "RTX HDR non Disponibile"],
    Sdr => ["HDR → SDR", "HDR 输出 → SDR", "HDR 輸出 → SDR", "Salida HDR → SDR", "Sortie HDR → SDR", "HDR 出力 → SDR", "HDR-Ausgabe → SDR", "HDR 출력 → SDR", "Saída HDR → SDR", "Uscita HDR → SDR"],
    Spatial => ["Spatial Filter Unavailable", "空间滤镜不可用", "空間濾鏡無法使用", "Filtro Espacial no Disponible", "Filtre Spatial Indisponible", "空間フィルターを利用できません", "Raumfilter nicht Verfügbar", "공간 필터 사용 불가", "Filtro Espacial Indisponível", "Filtro Spaziale non Disponibile"],
    Sharp => ["Upscale → Sharpen", "放大 → 仅锐化", "放大 → 僅銳化", "Escalado → Solo Nitidez", "Mise à l’Échelle → Netteté Seule", "拡大 → シャープ化のみ", "Skalierung → Nur Schärfen", "업스케일링 → 선명화만", "Ampliação → Apenas Nitidez", "Upscaling → Sola Nitidezza"],
    Ngu => ["NGU Weights Missing", "NGU 缺少权重", "NGU 缺少權重", "Faltan los Pesos de NGU", "Poids NGU Manquants", "NGU の重みがありません", "NGU-Gewichte Fehlen", "NGU 가중치 없음", "Pesos do NGU Ausentes", "Pesi NGU Mancanti"],
    Precision => ["NGU Auto → FP32", "NGU 自动 → FP32", "NGU 自動 → FP32", "NGU Automático → FP32", "NGU Auto → FP32", "NGU 自動 → FP32", "NGU Automatisch → FP32", "NGU 자동 → FP32", "NGU Automático → FP32", "NGU Automatico → FP32"],
    Heap => ["GPU Upload Heap Unavailable", "GPU 上传堆不可用", "GPU 上傳堆無法使用", "Memoria de Carga de GPU no Disponible", "Mémoire de Transfert GPU Indisponible", "GPU 転送用ヒープを利用できません", "GPU-Upload-Speicher Fehlt", "GPU 업로드 힙 사용 불가", "Memória de Envio à GPU Indisponível", "Memoria di Caricamento GPU non Disponibile"],
    P010 => ["Large P010 Staged", "大幅面 P010 中转上传", "大尺寸 P010 中繼上傳", "Búfer Intermedio para P010 Grande", "Tampon Intermédiaire pour le P010 Haute Résolution", "高解像度 P010 をバッファー経由で転送", "Große P010-Bilder Zwischengespeichert", "고해상도 P010 버퍼 경유", "Buffer Intermediário para P010 Grande", "Buffer Intermedio per P010 ad Alta Risoluzione"],
    Staged => ["Staged Upload", "使用中转上传", "使用中繼上傳", "Carga con Búfer Intermedio", "Transfert via Tampon", "バッファー経由で転送", "Upload über Zwischenpuffer", "버퍼 경유 업로드", "Envio via Buffer Intermediário", "Caricamento con Buffer Intermedio"],
    SlowUpload => ["Slow Writes → Staged", "直接写入慢 → 中转", "直接寫入慢 → 中繼", "Escritura Lenta → Búfer Intermedio", "Écriture Lente → Tampon Intermédiaire", "書き込み遅延 → バッファー経由", "Schreiben zu Langsam → Zwischenpuffer", "쓰기 지연 → 버퍼 경유", "Gravação Lenta → Buffer Intermediário", "Scrittura Lenta → Buffer Intermedio"],
    Reflex => ["Reflex Unavailable", "Reflex 不可用", "Reflex 無法使用", "Reflex no Disponible", "Reflex Indisponible", "Reflex を利用できません", "Reflex nicht Verfügbar", "Reflex 사용 불가", "Reflex Indisponível", "Reflex non Disponibile"],
    ReflexStall => ["Reflex Sleep over Budget", "Reflex 等待超时停用", "Reflex 等待逾時停用", "Espera de Reflex Excesiva", "Attente Reflex Trop Longue", "Reflex の待機時間超過", "Reflex-Wartezeit Überschritten", "Reflex 대기 시간 초과", "Espera do Reflex Muito Longa", "Attesa Reflex Eccessiva"],
    Provider => ["Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL", "Reflex → XeLL"],
    DisplayQueue => ["Shared Display Queue", "显示改用共享队列", "顯示改用共用佇列", "Cola de Pantalla Compartida", "File d’Affichage Partagée", "共有表示キューを使用", "Gemeinsame Anzeigewarteschlange", "공유 표시 대기열 사용", "Fila de Exibição Compartilhada", "Coda di Visualizzazione Condivisa"],
    Timer => ["Standard Timer", "改用普通定时器", "改用一般計時器", "Temporizador Estándar", "Minuteur Standard", "標準タイマーを使用", "Standardtimer", "표준 타이머 사용", "Temporizador Padrão", "Timer Standard"],
    Wake => ["Input Polling", "改用轮询输入", "改用輪詢輸入", "Sondeo de Entrada", "Interrogation de l’Entrée", "入力をポーリング", "Eingangsabfrage", "입력 폴링", "Sondagem de Entrada", "Polling dell’Ingresso"],
    Priority => ["Normal Thread Priority", "使用普通线程优先级", "使用一般執行緒優先順序", "Prioridad de Hilo Normal", "Priorité de Thread Normale", "通常のスレッド優先度", "Normale Threadpriorität", "일반 스레드 우선순위", "Prioridade de Thread Normal", "Priorità del Thread Normale"],
    Audio => ["Audio Unavailable", "音频不可用", "音訊無法使用", "Audio no Disponible", "Audio Indisponible", "音声を利用できません", "Audio nicht Verfügbar", "오디오 사용 불가", "Áudio Indisponível", "Audio non Disponibile"],
    AudioSource => ["Embedded → WASAPI", "嵌入音频 → WASAPI", "內嵌音訊 → WASAPI", "Audio Integrado → WASAPI", "Audio Intégré → WASAPI", "埋め込み音声 → WASAPI", "Eingebettetes Audio → WASAPI", "내장 오디오 → WASAPI", "Áudio Incorporado → WASAPI", "Audio Incorporato → WASAPI"],
    AudioPeriod => ["Standard Audio Period", "音频使用普通周期", "音訊使用一般週期", "Período de Audio Estándar", "Période Audio Standard", "標準の音声処理周期", "Standard-Audioperiode", "표준 오디오 주기", "Período de Áudio Padrão", "Periodo Audio Standard"],
    AudioLate => ["Audio Queue Empty", "音频队列已空", "音訊佇列已空", "Cola de Audio Vacía", "File Audio Vide", "音声キューが空です", "Audiopuffer Leer", "오디오 대기열 비어 있음", "Fila de Áudio Vazia", "Coda Audio Vuota"],
    AudioFill => ["Audio Dropouts", "音频断续", "音訊中斷", "Cortes de Audio", "Coupures Audio", "音切れが発生", "Tonaussetzer", "오디오 끊김", "Cortes no Áudio", "Interruzioni Audio"],
    AudioRestart => ["Audio Stream Reopened", "音频流重开", "音訊串流重開", "Flujo de Audio Reabierto", "Flux Audio Rouvert", "音声ストリームを再開", "Audiostream Erneut Geöffnet", "오디오 스트림 다시 열림", "Fluxo de Áudio Reaberto", "Flusso Audio Riaperto"],
    AudioReset => ["Audio Buffer Reset", "音频缓冲重置", "音訊緩衝重設", "Búfer de Audio Reiniciado", "Tampon Audio Réinitialisé", "音声バッファーをリセット", "Audiopuffer Zurückgesetzt", "오디오 버퍼 초기화", "Buffer de Áudio Reiniciado", "Buffer Audio Reimpostato"],
    AudioClock => ["Audio Clock Estimated", "音频时钟改用估算", "音訊時鐘改用估算", "Reloj de Audio Estimado", "Horloge Audio Estimée", "音声クロックを推定", "Audiotakt Geschätzt", "오디오 클록 추정", "Relógio de Áudio Estimado", "Clock Audio Stimato"],
    AudioDrop => ["Audio Packets Dropped", "音频包丢弃", "音訊封包捨棄", "Paquetes de Audio Descartados", "Paquets Audio Perdus", "音声パケットを破棄", "Audiopakete Verworfen", "오디오 패킷 삭제됨", "Pacotes de Áudio Descartados", "Pacchetti Audio Scartati"],
}
use Reason::*;

#[derive(Clone)]
pub(crate) struct FallbackLog {
    counts: [u64; Reason::ALL.len()],
}

impl Default for FallbackLog {
    fn default() -> Self {
        Self { counts: [0; Reason::ALL.len()] }
    }
}

impl FallbackLog {
    pub fn hit(&mut self, reason: Reason) {
        self.counts[reason as usize] += 1;
    }
    pub fn note(&mut self, reason: Reason) {
        self.at_least(reason, 1);
    }
    pub fn at_least(&mut self, reason: Reason, count: u64) {
        let n = &mut self.counts[reason as usize];
        *n = (*n).max(count);
    }
    pub fn merge(&mut self, other: &Self) {
        for (r, n) in other.entries() {
            self.at_least(r, n);
        }
    }
    pub fn entries(&self) -> impl Iterator<Item = (Reason, u64)> + '_ {
        Reason::ALL.iter().copied().zip(self.counts.iter().copied()).filter(|&(_, n)| n > 0)
    }
}

impl Snapshot {
    pub fn vrr_unavailable(&self) -> bool {
        self.applied_settings.is_some_and(|cfg| cfg.display_sync == DisplaySync::Vrr)
            && (!self.tearing_supported
                || self.driver_vrr.is_some_and(|d| d.supported == Some(false) && !d.possible && !d.active))
    }

    // Sample sticky status flags even while the dashboard is closed.
    pub fn collect_fallbacks(&mut self) {
        let vrr_unavailable = self.vrr_unavailable();
        let log = &mut self.fallbacks;
        for (condition, reason) in [
            (vrr_unavailable, Vrr),
            (!self.backend_error.is_empty(), Backend),
            (!self.vfg_index_error.is_empty(), Index),
            (!self.flow_error.is_empty(), Flow),
            (self.nr_fallback.is_some(), NrModel),
            (!self.nr_error.is_empty() && self.nr_model.is_none(), Nr),
            (!self.rtx_video.vsr_error.is_empty(), Vsr),
            (
                self.rtx_video.hdr_requested && (!self.rtx_video.hdr_error.is_empty() || !self.rtx_video.display_hdr),
                Hdr,
            ),
            (self.source.is_some_and(|s| s.is_hdr()) && self.presented > 0 && !self.rtx_video.output_hdr, Sdr),
            (!self.spatial_video.error.is_empty(), Spatial),
            (self.staged_uploads > 0, Staged),
        ] {
            if condition {
                log.note(reason);
            }
        }
        log.at_least(Capture, self.capture_replaced);
        log.at_least(Feedback, self.scanout.sample_overruns);
        log.at_least(MissedRefresh, self.display_lock.missed);
        log.at_least(Lock, self.display_lock.fallbacks);
        log.at_least(Suspend, self.display_lock.suspensions);
        if let Some(d) = self.decoder {
            if d.estimated_rate {
                log.note(FileRate);
            }
            if d.luma_unavailable {
                log.note(Luma);
            }
            if d.fallback {
                log.note(DecodeFailed);
            } else if !d.hardware {
                log.note(Decode);
            }
            log.at_least(Corrupt, d.skipped.into());
            log.at_least(Restart, d.resets.into());
        }
        match self.reflex.details.state() {
            ReflexState::Provider if self.reflex.requested.enabled() => log.note(Provider),
            ReflexState::Stalled => log.note(ReflexStall),
            ReflexState::Unavailable | ReflexState::Error if self.reflex.requested.enabled() => log.note(Reflex),
            _ => {}
        }
        if let Some(a) = &self.audio {
            if !a.error.is_empty() {
                log.note(Audio);
            }
            if a.normal_period {
                log.note(AudioPeriod);
            }
            if a.estimated_clock {
                log.note(AudioClock);
            }
            log.at_least(AudioReset, a.buffer_resets);
            log.at_least(AudioDrop, a.dropped_packets);
            log.at_least(AudioLate, a.empty_wakes);
            log.at_least(AudioFill, a.underrun_frames);
            log.at_least(AudioRestart, a.stream_reopens);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{audio::AudioReport, file_playback::DecodeStats, settings::Settings};

    #[test]
    fn performance_history_has_a_label_in_every_language() {
        for &reason in Reason::ALL {
            for lang in Language::ALL {
                let label = reason.label(lang);
                assert!(!label.trim().is_empty() && !label.contains(['\r', '\n', '\0']), "{reason:?} {lang:?}");
            }
        }
    }

    #[test]
    fn diagnostics_survive_recovery_and_stay_separate_from_visible_episodes() {
        let mut s = Snapshot {
            applied_settings: Some(Settings { display_sync: DisplaySync::Vrr, ..Settings::default() }),
            display_sync: Some(DisplaySync::Vrr),
            capture_replaced: 3,
            decoder: Some(DecodeStats { fallback: true, ..Default::default() }),
            audio: Some(AudioReport { stream_reopens: 2, ..Default::default() }),
            ..Default::default()
        };
        s.collect_fallbacks();
        s.collect_fallbacks();
        s.fallbacks.hit(Refresh);
        let mut next = Snapshot::default();
        next.fallbacks.merge(&s.fallbacks);
        next.collect_fallbacks();
        let rows: Vec<_> = next.fallbacks.entries().collect();
        assert!(rows.contains(&(Vrr, 1)) && rows.contains(&(Refresh, 1)));
        assert!(rows.contains(&(AudioRestart, 2)) && rows.contains(&(Capture, 3)));
        assert!(rows.contains(&(DecodeFailed, 1)) && !rows.contains(&(Decode, 1)));
        assert!(Snapshot::default().fallbacks.entries().next().is_none());
        let json = next.json(&FallbackLog::default());
        assert!(json.contains("\"Refresh\": 1"));
        assert!(json.contains("\"sustained_fallbacks\": {  }"));
    }
}
