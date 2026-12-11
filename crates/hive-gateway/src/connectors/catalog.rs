//! Catálogo de conectores: cada entrada es datos, no código. Generado desde el catálogo TypeScript
//! (packages/core/src/connectors/catalog.ts); el orden es el orden en que la UI muestra las categorías.
//!
//! - `McpOauth`: servidor MCP remoto (transporte http) con OAuth 2.1 y registro dinámico de cliente.
//! - `Nativo`: integración propia de Hive que ya existe (Google); se conecta con su flujo de siempre.
//!
//! Probados que NO sirven desde una app local (por eso no están): Dropbox y Figma solo registran a
//! socios aprobados; Alegra y Gamma solo aceptan una lista cerrada de direcciones de retorno;
//! Calendly exige https; Similarweb bloquea a los clientes automáticos. Slack, GitHub, HubSpot, Asana,
//! Xero, Box, Zendesk y DocuSign exigen una app registrada.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    McpOauth,
    Nativo,
}
impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Kind::McpOauth => "mcp-oauth",
            Kind::Nativo => "nativo",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Connector {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub kind: Kind,
    pub url: Option<&'static str>,
    pub google_service: Option<&'static str>,
    pub homepage: Option<&'static str>,
    pub default_confirm: Option<&'static str>,
}

pub const CONNECTORS: &[Connector] = &[
    Connector { id: "notion", name: "Notion", description: "Busca, lee y crea páginas y bases de datos de tu espacio de trabajo.", category: "productividad", kind: Kind::McpOauth, url: Some("https://mcp.notion.com/mcp"), google_service: None, homepage: Some("https://www.notion.com"), default_confirm: None },
    Connector { id: "atlassian", name: "Atlassian", description: "Consulta y gestiona incidencias de Jira y páginas de Confluence.", category: "productividad", kind: Kind::McpOauth, url: Some("https://mcp.atlassian.com/v2/mcp"), google_service: None, homepage: Some("https://www.atlassian.com"), default_confirm: None },
    Connector { id: "monday", name: "monday", description: "Consulta y actualiza tableros, elementos y proyectos del equipo.", category: "productividad", kind: Kind::McpOauth, url: Some("https://mcp.monday.com/mcp"), google_service: None, homepage: Some("https://monday.com"), default_confirm: None },
    Connector { id: "airtable", name: "Airtable", description: "Lee y edita bases, tablas y registros.", category: "productividad", kind: Kind::McpOauth, url: Some("https://mcp.airtable.com/mcp"), google_service: None, homepage: Some("https://airtable.com"), default_confirm: None },
    Connector { id: "clickup", name: "ClickUp", description: "Gestiona tareas, listas y documentos de tu espacio de trabajo.", category: "productividad", kind: Kind::McpOauth, url: Some("https://mcp.clickup.com/mcp"), google_service: None, homepage: Some("https://clickup.com"), default_confirm: None },
    Connector { id: "todoist", name: "Todoist", description: "Consulta y crea tareas y proyectos personales.", category: "productividad", kind: Kind::McpOauth, url: Some("https://ai.todoist.net/mcp"), google_service: None, homepage: Some("https://todoist.com"), default_confirm: None },
    Connector { id: "miro", name: "Miro", description: "Lee y organiza tableros de ideas y diagramas.", category: "productividad", kind: Kind::McpOauth, url: Some("https://mcp.miro.com"), google_service: None, homepage: Some("https://miro.com"), default_confirm: None },
    Connector { id: "jotform", name: "Jotform", description: "Consulta formularios y las respuestas recibidas.", category: "productividad", kind: Kind::McpOauth, url: Some("https://mcp.jotform.com"), google_service: None, homepage: Some("https://www.jotform.com"), default_confirm: None },
    Connector { id: "canva", name: "Canva", description: "Busca y crea diseños en tu cuenta.", category: "diseno", kind: Kind::McpOauth, url: Some("https://mcp.canva.com/mcp"), google_service: None, homepage: Some("https://www.canva.com"), default_confirm: None },
    Connector { id: "webflow", name: "Webflow", description: "Gestiona sitios, páginas y contenido del CMS.", category: "diseno", kind: Kind::McpOauth, url: Some("https://mcp.webflow.com/mcp"), google_service: None, homepage: Some("https://webflow.com"), default_confirm: None },
    Connector { id: "wix", name: "Wix", description: "Gestiona sitios, productos y contenido de tu cuenta de Wix.", category: "diseno", kind: Kind::McpOauth, url: Some("https://mcp.wix.com/mcp"), google_service: None, homepage: Some("https://www.wix.com"), default_confirm: None },
    Connector { id: "linear", name: "Linear", description: "Consulta y gestiona incidencias, proyectos y ciclos del equipo.", category: "desarrollo", kind: Kind::McpOauth, url: Some("https://mcp.linear.app/mcp"), google_service: None, homepage: Some("https://linear.app"), default_confirm: None },
    Connector { id: "sentry", name: "Sentry", description: "Revisa errores, incidencias y su contexto para depurar más rápido.", category: "desarrollo", kind: Kind::McpOauth, url: Some("https://mcp.sentry.dev/mcp"), google_service: None, homepage: Some("https://sentry.io"), default_confirm: None },
    Connector { id: "vercel", name: "Vercel", description: "Consulta proyectos, despliegues y registros.", category: "desarrollo", kind: Kind::McpOauth, url: Some("https://mcp.vercel.com"), google_service: None, homepage: Some("https://vercel.com"), default_confirm: Some("always") },
    Connector { id: "netlify", name: "Netlify", description: "Consulta y gestiona sitios y despliegues.", category: "desarrollo", kind: Kind::McpOauth, url: Some("https://netlify-mcp.netlify.app/mcp"), google_service: None, homepage: Some("https://www.netlify.com"), default_confirm: Some("always") },
    Connector { id: "supabase", name: "Supabase", description: "Consulta y administra proyectos, tablas y bases de datos.", category: "desarrollo", kind: Kind::McpOauth, url: Some("https://mcp.supabase.com/mcp"), google_service: None, homepage: Some("https://supabase.com"), default_confirm: Some("always") },
    Connector { id: "neon", name: "Neon", description: "Consulta y administra proyectos y bases de datos Postgres.", category: "desarrollo", kind: Kind::McpOauth, url: Some("https://mcp.neon.tech/mcp"), google_service: None, homepage: Some("https://neon.com"), default_confirm: Some("always") },
    Connector { id: "cloudflare", name: "Cloudflare", description: "Consulta y administra DNS, Workers y la configuración de tu cuenta.", category: "desarrollo", kind: Kind::McpOauth, url: Some("https://mcp.cloudflare.com/mcp"), google_service: None, homepage: Some("https://www.cloudflare.com"), default_confirm: Some("always") },
    Connector { id: "posthog", name: "PostHog", description: "Consulta analítica de producto, eventos y experimentos.", category: "datos", kind: Kind::McpOauth, url: Some("https://mcp.posthog.com/mcp"), google_service: None, homepage: Some("https://posthog.com"), default_confirm: None },
    Connector { id: "mixpanel", name: "Mixpanel", description: "Consulta métricas, embudos y retención.", category: "datos", kind: Kind::McpOauth, url: Some("https://mcp.mixpanel.com/mcp"), google_service: None, homepage: Some("https://mixpanel.com"), default_confirm: None },
    Connector { id: "ahrefs", name: "Ahrefs", description: "Consulta datos de SEO: backlinks, palabras clave y tráfico.", category: "datos", kind: Kind::McpOauth, url: Some("https://api.ahrefs.com/mcp/mcp"), google_service: None, homepage: Some("https://ahrefs.com"), default_confirm: None },
    Connector { id: "semrush", name: "Semrush", description: "Consulta datos de SEO y de la competencia.", category: "datos", kind: Kind::McpOauth, url: Some("https://mcp.semrush.com/v1/mcp"), google_service: None, homepage: Some("https://www.semrush.com"), default_confirm: None },
    Connector { id: "fireflies", name: "Fireflies", description: "Busca en las transcripciones y resúmenes de tus reuniones.", category: "reuniones", kind: Kind::McpOauth, url: Some("https://api.fireflies.ai/mcp"), google_service: None, homepage: Some("https://fireflies.ai"), default_confirm: None },
    Connector { id: "granola", name: "Granola", description: "Consulta las notas de tus reuniones.", category: "reuniones", kind: Kind::McpOauth, url: Some("https://mcp.granola.ai/mcp"), google_service: None, homepage: Some("https://www.granola.ai"), default_confirm: None },
    Connector { id: "intercom", name: "Intercom", description: "Consulta conversaciones y contactos de atención al cliente.", category: "soporte", kind: Kind::McpOauth, url: Some("https://mcp.intercom.com/mcp"), google_service: None, homepage: Some("https://www.intercom.com"), default_confirm: None },
    Connector { id: "mercado-pago", name: "Mercado Pago", description: "Consulta pagos, cobros y movimientos de tu cuenta.", category: "finanzas", kind: Kind::McpOauth, url: Some("https://mcp.mercadopago.com/mcp"), google_service: None, homepage: Some("https://www.mercadopago.com"), default_confirm: Some("always") },
    Connector { id: "stripe", name: "Stripe", description: "Consulta pagos, clientes y suscripciones.", category: "finanzas", kind: Kind::McpOauth, url: Some("https://mcp.stripe.com"), google_service: None, homepage: Some("https://stripe.com"), default_confirm: Some("always") },
    Connector { id: "paypal", name: "PayPal", description: "Consulta transacciones, facturas y pagos.", category: "finanzas", kind: Kind::McpOauth, url: Some("https://mcp.paypal.com/mcp"), google_service: None, homepage: Some("https://www.paypal.com"), default_confirm: Some("always") },
    Connector { id: "zapier", name: "Zapier", description: "Ejecuta acciones en miles de aplicaciones con tus automatizaciones.", category: "automatizacion", kind: Kind::McpOauth, url: Some("https://mcp.zapier.com/api/mcp/mcp"), google_service: None, homepage: Some("https://zapier.com"), default_confirm: None },
    Connector { id: "google-gmail", name: "Gmail", description: "Lee, busca y redacta correos. Usa la conexión de Google de Hive.", category: "google", kind: Kind::Nativo, url: None, google_service: Some("gmail"), homepage: None, default_confirm: None },
    Connector { id: "google-calendar", name: "Google Calendar", description: "Consulta tu agenda y crea eventos. Usa la conexión de Google de Hive.", category: "google", kind: Kind::Nativo, url: None, google_service: Some("calendar"), homepage: None, default_confirm: None },
    Connector { id: "google-drive", name: "Google Drive", description: "Busca y lee archivos de tu Drive. Usa la conexión de Google de Hive.", category: "google", kind: Kind::Nativo, url: None, google_service: Some("drive"), homepage: None, default_confirm: None },
];

pub fn get(id: &str) -> Option<&'static Connector> {
    CONNECTORS.iter().find(|c| c.id == id)
}

