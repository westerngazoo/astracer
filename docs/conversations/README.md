# Conversaciones de diseño

Una guía de Livewalk escrita como una plática entre Gustavo (pregunta) y
Claude (responde), para entender **por qué** el código está como está: la
arquitectura, los patrones de diseño, el clean code y los modismos de Rust
que aparecen en él.

No reemplaza a [`AGENTS.md`](../../AGENTS.md) (las reglas), a los
[ADR](../decisions/) (las decisiones, una por archivo) ni al README (qué es y
cómo se usa). Aquí se explica el razonamiento, con ejemplos del código real.

## Cómo leerla

- Cada capítulo parte de preguntas concretas y cada respuesta apunta al
  archivo donde se ve. Si el código cambia y una referencia ya no coincide,
  el código manda: corrige el capítulo.
- Cada capítulo cierra con **Qué aprendimos**: el principio, el patrón y el
  modismo de Rust, en una línea cada uno, para repasar rápido.
- Todo lo que se afirma se comprobó en el código al escribirlo. Lo que es una
  opinión o una analogía con otro sistema se dice como tal.

## Capítulos

1. [Cómo corre Livewalk](01-como-corre.md): del comando al resultado, los
   dos cachés, y por qué el grafo y las consultas viven donde viven.
2. [La caminata guiada](02-caminata-guiada.md): lo que enseñó construir
   `Walkthrough` (un solo punto de decisión, el dato limpio desde el origen,
   y lo que quedó sin resolver).
