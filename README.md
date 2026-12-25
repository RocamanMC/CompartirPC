<div align="center">
  <img src="assets/logo.png" alt="CompartirPC Logo" width="140" />

  <h1>CompartirPC</h1>
  <p>
    <strong>KVM, transferencia de archivos, portapapeles compartido, segunda pantalla virtual y audio por LAN para Windows</strong>
    <br />
    Escrito en Rust · Ligero · Cifrado ChaCha20-Poly1305 opcional · Sin servidores externos
  </p>

  <p>
    <a href="https://github.com/RocamanMC/CompartirPC/releases/latest/download/compartirpc.exe">
      <img src="https://img.shields.io/badge/Descargar_CompartirPC.exe-Windows_x64-3B82F6?style=for-the-badge&logo=windows&logoColor=white" alt="Descargar CompartirPC.exe" />
    </a>
    <a href="https://github.com/RocamanMC/CompartirPC/releases/latest">
      <img src="https://img.shields.io/badge/Ver_lanzamientos-GitHub_Releases-1F2937?style=for-the-badge&logo=github&logoColor=white" alt="Ver lanzamientos" />
    </a>
  </p>

  <p>
    <img src="https://img.shields.io/badge/Rust-2021-orange?style=flat-square&logo=rust&logoColor=white" alt="Rust" />
    <img src="https://img.shields.io/badge/Platform-Windows_10%2F11-0078D4?style=flat-square&logo=windows&logoColor=white" alt="Windows" />
    <img src="https://img.shields.io/badge/Cifrado-ChaCha20--Poly1305-10B981?style=flat-square" alt="Cifrado" />
    <img src="https://img.shields.io/badge/RAM-~80_MB-6366F1?style=flat-square" alt="RAM" />
  </p>
</div>

---

## Qué incluye

- **Ratón y teclado compartidos (KVM):** cuadrícula visual **5×3** con sincronización automática (`GridSync`), cursor local oculto al pasar al otro equipo y salto limpio sin bloquearse si el otro PC está apagado.
- **Envío de archivos por borde:** arrastra cualquier archivo hacia el borde donde está tu otro PC. Si no hay equipos en línea, no aparece nada ni molesta.
- **Portapapeles bidireccional:** sincronización instantánea de **texto e imágenes (`CF_DIB`)** entre equipos de la misma red.
- **Segunda pantalla virtual (`MttVDD`):** usa una ventana de tu PC como monitor extendido del portátil mediante DXGI + JPEG adaptativo, con modo interactivo (clic, scroll y teclado). Se extiende automáticamente solo mientras el visor está abierto.
- **Audio por LAN (`WASAPI`):** escucha el audio del portátil en tus cascos del PC con cambio automático entre `VB-Cable` y los altavoces reales.
- **Seguridad LAN:** cifrado real **AEAD `ChaCha20-Poly1305`** (clave derivada del PIN con `SHA-256`) en todos los canales cuando configuras el mismo PIN en ambos equipos.
- **Auto-actualización por LAN:** cuando ejecutas una compilación más reciente en uno de tus equipos, los demás se actualizan solos.

---

## Capturas

> Todas las capturas están limpiadas/editadas para no mostrar nombres de equipo reales, IPs privadas ni datos personales.

### Inicio · Cuadrícula 5×3 e interruptores rápidos
![Inicio](docs/screenshots/inicio.png)

### Pantalla · Segunda pantalla virtual y audio por LAN
![Pantalla](docs/screenshots/pantalla.png)

### Ajustes · Tema, red, sensibilidad y sistema
![Ajustes](docs/screenshots/ajustes.png)

### Logs · Registro de eventos en tiempo real
![Logs](docs/screenshots/logs.png)

---

## Descarga rápida

1. Pulsa el botón **Descargar CompartirPC.exe** de arriba (o ve a [Releases](https://github.com/RocamanMC/CompartirPC/releases/latest)).
2. Guárdalo en una carpeta dedicada (por ejemplo `C:\CompartirPC\compartirpc.exe`) en cada PC.
3. Ejecútalo en ambos equipos conectados a la misma red local.

> **Nota:** `compartirpc.exe` es autónomo e incluye el driver de pantalla virtual `MttVDD` integrado. Para audio virtual (opcional) se descarga VB-Cable oficial en 1 clic desde la propia pestaña *Pantalla*.

---

## Atajos útiles

| Atajo | Acción |
| --- | --- |
| `Ctrl + Alt + Q` | Cierre de emergencia y liberación inmediata del cursor |
| `Scroll Lock` | Suelta el cursor y vuelve al equipo local |
| `F11` / `Esc` | Pantalla completa / salir en el visor de segunda pantalla |

---

## Compilar desde código fuente

Requisitos: [Rust](https://rustup.rs/) (toolchain MSVC) en Windows 10/11 x64.

```powershell
git clone https://github.com/RocamanMC/CompartirPC.git
cd CompartirPC
cargo build --release
```

El ejecutable se genera en `target\release\compartirpc.exe`.

---

## Seguridad y red (puertos LAN)

| Puerto | Protocolo | Uso |
| --- | --- | --- |
| `45890` | UDP | Descubrimiento local y estado `audio_listen` |
| `45891` | UDP | Movimiento de ratón de baja latencia |
| `45892` | TCP | Control KVM, `GridSync` y portapapeles |
| `45895` | TCP | Transferencia de archivos |
| `45896` | TCP | Stream de segunda pantalla virtual |
| `45897` | TCP | Auto-actualización entre equipos |
| `45898` | UDP | Audio `WASAPI` en tiempo real |

Si configuras un **PIN de seguridad LAN** en *Ajustes*, todo el contenido de control, portapapeles, archivos, pantalla y audio viaja cifrado y autenticado con `ChaCha20-Poly1305`.
