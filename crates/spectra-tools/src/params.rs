// Descriptions volontairement télégraphiques : les schémas d'outils sont
// rechargés dans le contexte de l'agent à CHAQUE session, chaque mot coûte.
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaunchParams {
    #[schemars(description = "Dossier projet (clé de session). Défaut: cwd")]
    pub project: Option<String>,
    #[schemars(description = "auto (défaut) | attach | spawn")]
    pub mode: Option<String>,
    #[schemars(description = "Sans fenêtre (défaut: non)")]
    pub headless: Option<bool>,
    #[schemars(description = "Ton id d'agent : onglets à toi seul ; repasse-le en `session`")]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(description = "Avec session : cookies séparés")]
    pub isolated: Option<bool>,
    #[schemars(description = "Avec session : pid de l'agent (sa disparition ferme la session)")]
    pub owner_pid: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PageScopedParams {
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(description = "Seulement les changements depuis le dernier état")]
    pub diff_only: Option<bool>,
    #[schemars(skip)]
    pub check_a11y: Option<bool>,
    #[schemars(skip)]
    pub detail: Option<String>,
    #[schemars(description = "smart (défaut, compact) | full (tout) | read (texte lisible)")]
    pub mode: Option<String>,
    #[schemars(description = "Budget de caractères (défaut 4000 ≈ 1150 jetons)")]
    pub max_chars: Option<usize>,
    #[schemars(description = "Limiter au sous-arbre de cette ref")]
    pub root_ref: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NavigateParams {
    #[schemars(description = "URL, ou back | forward | reload")]
    pub url: String,
    #[schemars(description = "load (défaut) | networkidle")]
    pub wait_until: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RefParams {
    #[schemars(description = "Ref (e12) ou libellé exact (Valider ; « Ligne 3 > Supprimer » si répété)")]
    pub r#ref: String,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub diff_only: Option<bool>,
    #[schemars(skip)]
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TypeParams {
    #[schemars(description = "Ref ou libellé exact du champ")]
    pub r#ref: String,
    #[schemars(description = "Texte à saisir")]
    pub text: String,
    #[schemars(description = "Entrée après la saisie")]
    pub submit: Option<bool>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub diff_only: Option<bool>,
    #[schemars(skip)]
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FormField {
    #[schemars(description = "Ref (e12) OU libellé du champ (Prénom) ; « Question > Option » si des options se répètent")]
    pub r#ref: String,
    #[schemars(description = "Texte ; option d'une liste ; oui/non pour case, radio, interrupteur")]
    pub value: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FillFormParams {
    pub fields: Vec<FormField>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub diff_only: Option<bool>,
    #[schemars(skip)]
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SelectOptionParams {
    pub r#ref: String,
    #[schemars(description = "Texte ou valeur de l'option")]
    pub value: String,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub diff_only: Option<bool>,
    #[schemars(skip)]
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScreenshotParams {
    #[schemars(description = "Élément à capturer (sinon viewport)")]
    pub r#ref: Option<String>,
    #[schemars(description = "Page entière")]
    pub full_page: Option<bool>,
    #[schemars(skip)]
    pub format: Option<String>,
    #[schemars(skip)]
    pub max_width: Option<u32>,
    #[schemars(skip)]
    pub quality: Option<u8>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FindParams {
    #[schemars(description = "Ce que tu cherches: texte, et/ou rôle (bouton, lien, champ, case, onglet, titre)")]
    pub query: String,
    #[schemars(description = "Résultats max (défaut 8)")]
    pub limit: Option<usize>,
    #[schemars(description = "Filtrer par rôle (bouton, lien, champ…)")]
    pub role: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadParams {
    #[schemars(description = "Limiter à cet élément (sinon contenu principal)")]
    pub r#ref: Option<String>,
    #[schemars(description = "Reprise de lecture (caractères)")]
    pub offset: Option<usize>,
    #[schemars(description = "Taille max (défaut 4000)")]
    pub max_chars: Option<usize>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PressParams {
    #[schemars(description = "Touche ou combinaison: Enter, Escape, Tab, ArrowDown, Control+a, Shift+Tab, a…")]
    pub key: String,
    #[schemars(description = "Donner d'abord le focus à cet élément")]
    pub r#ref: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub diff_only: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrollParams {
    #[schemars(description = "down (défaut) | up | top | bottom")]
    pub direction: Option<String>,
    #[schemars(description = "Pixels (défaut: une page)")]
    pub amount: Option<i64>,
    #[schemars(description = "Amener cet élément dans la vue")]
    pub r#ref: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitForParams {
    #[schemars(description = "Texte attendu")]
    pub text: Option<String>,
    #[schemars(description = "Ref attendue (visible)")]
    pub r#ref: Option<String>,
    #[schemars(description = "Délai max ms (défaut 5000)")]
    pub timeout_ms: Option<u64>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConsoleMessagesParams {
    #[schemars(description = "error | warning | all")]
    pub level: Option<String>,
    #[schemars(description = "Après ce timestamp ms")]
    pub since_ts: Option<u64>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NetworkRequestsParams {
    #[schemars(description = "4xx | 5xx | all")]
    pub status_filter: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NetworkRequestDetailParams {
    pub request_id: String,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EvaluateParams {
    #[schemars(description = "Expression JS")]
    pub expression: String,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PerformanceMetricsParams {
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TabsParams {
    #[schemars(description = "list | new | close | select | clean")]
    pub action: String,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    pub page_id: Option<String>,
    #[schemars(description = "URL pour new")]
    pub url: Option<String>,
    #[schemars(description = "Pour new : contexte isolé (cookies et sessions séparés, même Chrome)")]
    pub isolated: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileUploadParams {
    #[schemars(description = "Ref de l'<input type=file> lui-même")]
    pub r#ref: String,
    #[schemars(description = "Chemins absolus")]
    pub paths: Vec<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunRecipeParams {
    #[schemars(skip)]
    pub project: String,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(description = "Nom sans .mjs")]
    pub recipe: String,
    pub args: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SessionsParams {
    #[schemars(description = "list | end | close | close_all | gc")]
    pub action: String,
    #[schemars(description = "Pour end")]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReportParams {
    #[schemars(description = "Depuis ce timestamp ms")]
    pub since_ts: Option<u64>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SequenceAction {
    #[schemars(description = "click | type | select_option | hover | press | wait")]
    pub op: String,
    #[serde(default)]
    #[schemars(description = "Ref ou libellé exact, même d'un élément qui n'apparaîtra qu'après l'étape précédente (inutile pour press, wait)")]
    pub r#ref: String,
    #[schemars(description = "Texte (type), option (select_option), touche (press), texte attendu (wait)")]
    pub value: Option<String>,
    #[schemars(skip)]
    pub on_error: Option<String>,
    #[schemars(skip)]
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StorageStateParams {
    #[schemars(description = "export | import")]
    pub action: String,
    #[schemars(description = "Pour import: l'objet d'un export")]
    pub state: Option<serde_json::Value>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DragParams {
    pub from_ref: String,
    pub to_ref: String,
    #[schemars(description = "Étapes intermédiaires (défaut 5)")]
    pub steps: Option<u32>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub diff_only: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ActSequenceParams {
    pub actions: Vec<SequenceAction>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
    #[schemars(skip)]
    pub diff_only: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ContextParams {
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BudgetParams {
    #[schemars(description = "status (défaut) | set | reset | off")]
    pub action: Option<String>,
    #[schemars(description = "Limite en jetons (pour set)")]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AuditParams {
    #[schemars(description = "Accessibilité (défaut oui)")]
    pub a11y: Option<bool>,
    #[schemars(description = "Performance (défaut oui)")]
    pub perf: Option<bool>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SourceParams {
    #[schemars(description = "Ref de l'élément")]
    pub r#ref: Option<String>,
    #[schemars(description = "Texte affiché à retrouver dans le code")]
    pub text: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct VisualParams {
    #[schemars(description = "compare (défaut) | baseline | accept | list")]
    pub action: Option<String>,
    #[schemars(description = "Nom de la référence (défaut: page)")]
    pub name: Option<String>,
    #[schemars(description = "Un seul élément (sinon la vue)")]
    pub r#ref: Option<String>,
    #[schemars(description = "Page entière")]
    pub full_page: Option<bool>,
    #[schemars(description = "Tolérance couleur (défaut 18)")]
    pub tolerance: Option<f64>,
    #[schemars(description = "Refs à masquer (horloge, avatar…)")]
    pub ignore_refs: Option<Vec<String>>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RecipeParams {
    #[schemars(description = "record | stop | run | list | show | delete | expect")]
    pub action: String,
    #[schemars(description = "Nom de la recette")]
    pub name: Option<String>,
    #[schemars(description = "Description (record)")]
    pub description: Option<String>,
    #[schemars(description = "Texte à vérifier (expect)")]
    pub text: Option<String>,
    #[schemars(description = "Variables du rejeu : {nom: valeur}")]
    pub args: Option<std::collections::HashMap<String, String>>,
    #[schemars(description = "À stop : {valeur littérale: nom de variable} pour ne pas écrire une valeur dans la recette")]
    pub vars: Option<std::collections::HashMap<String, String>>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SuiteParams {
    #[schemars(description = "Recettes à lancer (défaut: toutes)")]
    pub names: Option<Vec<String>>,
    #[schemars(description = "Recette lancée d'abord et seule (ex. connexion) ; la session reste pour les autres")]
    pub setup: Option<String>,
    #[schemars(description = "Onglets en parallèle (défaut 3, max 6)")]
    pub parallel: Option<usize>,
    #[schemars(description = "Un contexte isolé (cookies séparés) par recette")]
    pub isolated: Option<bool>,
    #[schemars(description = "Variables des recettes {nom: valeur}")]
    pub args: Option<std::collections::HashMap<String, String>>,
    #[schemars(description = "Onglets en échec gardés ouverts pour inspection (défaut 1, max 4 ; 0 = tous fermés)")]
    pub keep_failed: Option<usize>,
    #[schemars(description = "Délai max par recette en secondes (défaut 120)")]
    pub timeout_s: Option<u64>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DialogParams {
    #[schemars(description = "status (défaut) | accept | dismiss")]
    pub action: Option<String>,
    #[schemars(description = "Texte pour un prompt accepté")]
    pub text: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct HmrParams {
    #[schemars(description = "Délai max ms (défaut 8000)")]
    pub timeout_ms: Option<u64>,
    #[schemars(description = "Depuis ce timestamp ms (défaut: non consommé)")]
    pub since_ts: Option<u64>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProveParams {
    #[schemars(description = "Nom de la recette")]
    pub name: String,
    #[schemars(description = "Variables {nom: valeur}")]
    pub args: Option<std::collections::HashMap<String, String>>,
    #[schemars(description = "Sous-dossier des preuves")]
    pub label: Option<String>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DesignParams {
    #[schemars(description = "Profil de style JSON (chemin)")]
    pub profile: String,
    #[schemars(description = "Largeurs (défaut: celles du profil)")]
    pub widths: Option<Vec<u32>>,
    #[schemars(description = "light | dark (défaut: ceux du profil)")]
    pub themes: Option<Vec<String>>,
    #[schemars(description = "Enregistrer les captures (défaut oui)")]
    pub screenshots: Option<bool>,
    #[schemars(description = "Constats max (défaut 40)")]
    pub max_findings: Option<usize>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
    #[schemars(skip)]
    pub page_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RenderParams {
    #[schemars(description = "URL http(s) à rendre")]
    pub url: String,
    #[schemars(description = "Délai max s (défaut 30)")]
    pub timeout_s: Option<u64>,
    #[schemars(description = "Joindre les JSON fetch/XHR")]
    pub json_responses: Option<bool>,
    #[schemars(skip)]
    pub project: Option<String>,
    #[schemars(skip)]
    #[serde(alias = "agent_id")]
    pub session: Option<String>,
}
